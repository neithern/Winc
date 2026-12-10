//! macOS 原生顶部菜单栏、程序坞菜单、无窗口重开与原生右键菜单。
//!
//! 直接基于 `winit` 已引入的 `objc2` 调用 `AppKit`，不引入额外重型依赖。

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, OsStr, c_char};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{Encode, class, ffi, msg_send, sel};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

use crate::menu::{ContextItem, MenuCommand, PopupEntry};

/// `winit` 0.30 的应用委托类名。
const DELEGATE: &CStr = c"WinitApplicationDelegate";
/// 统一菜单动作名，挂在 `winit` 应用委托上。
const MENU_ACTION: &CStr = c"tincMenuCommand:";

const MOD_SHIFT: usize = 1 << 17;
const MOD_CONTROL: usize = 1 << 18;
const MOD_OPTION: usize = 1 << 19;
const MOD_COMMAND: usize = 1 << 20;

/// 菜单命令回调（主线程调用）。
type CommandHandler = Box<dyn Fn(MenuCommand) + Send + Sync>;

static COMMAND_HANDLER: OnceLock<CommandHandler> = OnceLock::new();

/// 程序坞菜单持有器（仅主线程访问）。
struct DockMenu(Retained<AnyObject>);

// SAFETY: 仅在主线程创建和读取（`applicationDockMenu:` 由 AppKit 在主线程调用）。
unsafe impl Send for DockMenu {}
// SAFETY: 仅在主线程读取，不存在并发可变访问。
unsafe impl Sync for DockMenu {}

static DOCK_MENU: OnceLock<DockMenu> = OnceLock::new();

/// 系统交来要打开的文件、目录或 `ssh://` 链接时的回调。
type OpenHandler = Box<dyn Fn(Vec<crate::app::OpenTarget>) + Send + Sync>;

static OPEN_HANDLER: OnceLock<OpenHandler> = OnceLock::new();

/// 注册访达「打开方式 → Tinc」、拖到程序坞图标、`ssh://` 链接与「服务 → 在 Tinc 中打开」回调。
///
/// 必须在 `EventLoop::build()` 之后、`run_app` 之前调用，以便冷启动时能收到系统在
/// `applicationDidFinishLaunching:` 之前投递的目标；重复调用会被忽略。
pub fn on_open_files(open: impl Fn(Vec<crate::app::OpenTarget>) + Send + Sync + 'static) {
    if OPEN_HANDLER.set(Box::new(open)).is_err() {
        return;
    }

    type OpenUrls = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);
    type OpenService = extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut AnyObject,
        *mut AnyObject,
        *mut *mut AnyObject,
    );

    extern "C-unwind" fn open_urls(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        urls: *mut AnyObject,
    ) {
        // SAFETY: `urls` 由 AppKit 传入，非空时为元素均为 `NSURL` 的 `NSArray`。
        let targets = unsafe {
            urls.as_ref()
                .map(|urls| url_targets(urls))
                .unwrap_or_default()
        };
        dispatch_open_targets(targets);
    }

    extern "C-unwind" fn open_service(
        _this: *mut AnyObject,
        _cmd: Sel,
        pasteboard: *mut AnyObject,
        _user_data: *mut AnyObject,
        _error: *mut *mut AnyObject,
    ) {
        // SAFETY: `pasteboard` 由 AppKit 服务系统传入，在本次调用期间有效。
        let targets = unsafe {
            pasteboard
                .as_ref()
                .map(|pb| service_paths(pb))
                .unwrap_or_default()
                .into_iter()
                .map(crate::app::OpenTarget::Path)
                .collect()
        };
        dispatch_open_targets(targets);
    }

    let Some(delegate_cls) = AnyClass::get(DELEGATE) else {
        return;
    };

    // SAFETY: 函数指针签名与 Objective-C 类型编码严格一致，且在主线程注册服务提供者。
    unsafe {
        let urls_imp = std::mem::transmute::<OpenUrls, Imp>(open_urls);
        add_raw_method(delegate_cls, sel!(application:openURLs:), urls_imp, c"v@:@@");

        let service_imp = std::mem::transmute::<OpenService, Imp>(open_service);
        if add_raw_method(
            delegate_cls,
            sel!(openInTinc:userData:error:),
            service_imp,
            c"v@:@@^@",
        ) {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            if let Some(app) = app.as_ref() {
                let delegate: *mut AnyObject = msg_send![app, delegate];
                if let Some(delegate) = delegate.as_ref() {
                    let () = msg_send![app, setServicesProvider: delegate];
                }
            }
        }
    }
}

fn dispatch_open_targets(targets: Vec<crate::app::OpenTarget>) {
    if !targets.is_empty()
        && let Some(open) = OPEN_HANDLER.get()
    {
        open(targets);
    }
}

/// 取出 `NSArray<NSURL *>` 中的本地文件路径和 `ssh://` 链接，跳过其他网址。
///
/// # Safety
///
/// `urls` 必须是元素均为 `NSURL` 的有效 `NSArray`。
unsafe fn url_targets(urls: &AnyObject) -> Vec<crate::app::OpenTarget> {
    // SAFETY: 由调用方保证 `urls` 有效；`count`、`objectAtIndex:` 与 `absoluteString` 均为公开 API。
    unsafe {
        let count: usize = msg_send![urls, count];
        (0..count)
            .filter_map(|i| {
                let url: *mut AnyObject = msg_send![urls, objectAtIndex: i];
                let url = url.as_ref()?;
                if let Some(path) = files::url_path(url) {
                    return Some(crate::app::OpenTarget::Path(path));
                }
                let text: *mut AnyObject = msg_send![url, absoluteString];
                let text = files::rust_string(text.as_ref()?)?;
                text.get(..6)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ssh://"))
                    .then_some(crate::app::OpenTarget::SshUrl(text))
            })
            .collect()
    }
}

/// 取出 `NSArray<NSURL *>` 中的本地文件路径。
///
/// # Safety
///
/// `urls` 必须是元素均为 `NSURL` 的有效 `NSArray`。
unsafe fn file_paths(urls: &AnyObject) -> Vec<PathBuf> {
    // SAFETY: 由调用方保证 `urls` 有效；`count` 与 `objectAtIndex:` 为 `NSArray` 公开方法。
    unsafe {
        let count: usize = msg_send![urls, count];
        (0..count)
            .filter_map(|i| {
                let url: *mut AnyObject = msg_send![urls, objectAtIndex: i];
                files::url_path(url.as_ref()?)
            })
            .collect()
    }
}

/// 从服务剪贴板读取本地文件路径。
///
/// # Safety
///
/// `pasteboard` 必须是有效的 `NSPasteboard`。
unsafe fn service_paths(pasteboard: &AnyObject) -> Vec<PathBuf> {
    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        static NSPasteboardURLReadingFileURLsOnlyKey: &'static AnyObject;
    }

    // SAFETY: 使用 AppKit 公开 API 读取文件 URL；选项限定只返回 `NSURL` 文件链接。
    unsafe {
        let classes: *mut AnyObject = msg_send![class!(NSArray), arrayWithObject: class!(NSURL)];
        let yes: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: Bool::YES];
        let options: *mut AnyObject = msg_send![
            class!(NSDictionary),
            dictionaryWithObject: yes,
            forKey: NSPasteboardURLReadingFileURLsOnlyKey
        ];
        let urls: *mut AnyObject =
            msg_send![pasteboard, readObjectsForClasses: classes, options: options];
        urls.as_ref()
            .map(|urls| file_paths(urls))
            .unwrap_or_default()
    }
}

/// Tinc 的默认 Bundle ID（开发态直接运行二进制时作兜底）。
const TINC_BUNDLE_ID: &str = "com.deeix.tinc";
/// macOS 系统「终端」的 Bundle ID。
const APPLE_TERMINAL_BUNDLE_ID: &str = "com.apple.Terminal";
/// Launch Services `kLSRolesAll`。
const LS_ROLES_ALL: u32 = 0xFFFF_FFFF;
/// 设为默认终端时一并绑定的终端文件类型。
const DEFAULT_TERMINAL_UTIS: [&str; 2] = [
    "com.apple.terminal.shell-script",
    "public.unix-executable",
];

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn LSCopyDefaultRoleHandlerForContentType(
        content_type: *const AnyObject,
        role: u32,
    ) -> *mut AnyObject;
    fn LSSetDefaultRoleHandlerForContentType(
        content_type: *const AnyObject,
        role: u32,
        handler_bundle_id: *const AnyObject,
    ) -> i32;
    fn LSCopyDefaultHandlerForURLScheme(url_scheme: *const AnyObject) -> *mut AnyObject;
    fn LSSetDefaultHandlerForURLScheme(
        url_scheme: *const AnyObject,
        handler_bundle_id: *const AnyObject,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const AnyObject);
}

fn current_bundle_id() -> String {
    // SAFETY: `NSBundle.mainBundle.bundleIdentifier` 为 Foundation 公开 API。
    unsafe {
        let bundle: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
        bundle
            .as_ref()
            .and_then(|b| {
                let id: *mut AnyObject = msg_send![b, bundleIdentifier];
                files::rust_string(id.as_ref()?)
            })
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| TINC_BUNDLE_ID.to_owned())
    }
}

fn copy_cf_string(raw: *mut AnyObject) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` 由 `LSCopy*` 返回且非空，归调用方所有，拷贝后立即 `CFRelease`。
    unsafe {
        let text = raw.as_ref().and_then(|s| files::rust_string(s));
        CFRelease(raw.cast_const());
        text
    }
}

/// 检查 Tinc 当前是否为系统默认终端（`.command` 与 `ssh://` 均指向本应用）。
pub fn is_default_terminal() -> bool {
    let target = current_bundle_id();
    let Some(command_uti) = ns_string(DEFAULT_TERMINAL_UTIS[0]) else {
        return false;
    };
    let Some(ssh_scheme) = ns_string("ssh") else {
        return false;
    };
    // SAFETY: `NSString` 与 `CFStringRef` 免费桥接，调用期间有效；返回值通过 `copy_cf_string` 释放。
    unsafe {
        let uti_handler = copy_cf_string(LSCopyDefaultRoleHandlerForContentType(
            Retained::as_ptr(&command_uti),
            LS_ROLES_ALL,
        ));
        let ssh_handler = copy_cf_string(LSCopyDefaultHandlerForURLScheme(Retained::as_ptr(
            &ssh_scheme,
        )));
        uti_handler.is_some_and(|h| h.eq_ignore_ascii_case(&target))
            && ssh_handler.is_some_and(|h| h.eq_ignore_ascii_case(&target))
    }
}

/// 将 Tinc 设为系统默认终端（`make_default = true`）或恢复为系统「终端」（`false`）。
///
/// 绑定/恢复范围：`.command`（`com.apple.terminal.shell-script`）、Unix 可执行文件
/// （`public.unix-executable`）与 `ssh://` 链接；返回是否全部设置成功。
pub fn set_default_terminal(make_default: bool) -> bool {
    let bundle_id = if make_default {
        current_bundle_id()
    } else {
        APPLE_TERMINAL_BUNDLE_ID.to_owned()
    };
    let Some(handler) = ns_string(&bundle_id) else {
        return false;
    };
    let mut ok = true;
    for uti in DEFAULT_TERMINAL_UTIS {
        if let Some(uti_ns) = ns_string(uti) {
            // SAFETY: `NSString` 与 `CFStringRef` 免费桥接，在调用期间有效。
            let status = unsafe {
                LSSetDefaultRoleHandlerForContentType(
                    Retained::as_ptr(&uti_ns),
                    LS_ROLES_ALL,
                    Retained::as_ptr(&handler),
                )
            };
            if status != 0 {
                ok = false;
            }
        }
    }
    if let Some(ssh_ns) = ns_string("ssh") {
        // SAFETY: `NSString` 与 `CFStringRef` 免费桥接，在调用期间有效。
        let status = unsafe {
            LSSetDefaultHandlerForURLScheme(
                Retained::as_ptr(&ssh_ns),
                Retained::as_ptr(&handler),
            )
        };
        if status != 0 {
            ok = false;
        }
    }
    ok
}

/// 发送一条 macOS 原生桌面通知（在后台线程异步调用 `osascript`，开发态与 `.app` 均安全可用）。
pub fn post_notification(title: &str, subtitle: &str, body: &str) {
    let title = sanitize_applescript(if title.trim().is_empty() { "Tinc" } else { title }, 120);
    let subtitle = sanitize_applescript(subtitle, 120);
    let body = sanitize_applescript(body, 240);
    let script = if subtitle.is_empty() {
        format!("display notification \"{body}\" with title \"{title}\"")
    } else {
        format!("display notification \"{body}\" with title \"{title}\" subtitle \"{subtitle}\"")
    };
    let _ = std::thread::Builder::new()
        .name("tinc-notify".to_owned())
        .spawn(move || {
            let _ = std::process::Command::new("osascript")
                .args(["-e", &script])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        });
}

fn sanitize_applescript(input: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in input.chars().take(max_chars) {
        if ch.is_control() {
            if matches!(ch, '\n' | '\r' | '\t') {
                out.push(' ');
            }
            continue;
        }
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.trim().to_owned()
}

/// 安装 macOS 原生菜单栏、程序坞菜单及无窗口点击 Dock 重开处理。
///
/// 应在事件循环启动后（`resumed` 内）调用一次；重复调用会被忽略。
pub fn install_menus(on_command: impl Fn(MenuCommand) + Send + Sync + 'static) {
    if COMMAND_HANDLER.set(Box::new(on_command)).is_err() {
        return;
    }

    extern "C-unwind" fn menu_command(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
        // SAFETY: `sender` 是 AppKit 传入的 `NSMenuItem`，在回调期间有效。
        let tag: Option<isize> = unsafe { sender.as_ref().map(|item| msg_send![item, tag]) };
        if let Some(cmd) = tag.and_then(MenuCommand::from_tag)
            && let Some(handler) = COMMAND_HANDLER.get()
        {
            handler(cmd);
        }
    }

    extern "C-unwind" fn should_reopen(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        visible: Bool,
    ) -> Bool {
        if !visible.as_bool()
            && let Some(handler) = COMMAND_HANDLER.get()
        {
            handler(MenuCommand::NewWindow);
        }
        Bool::YES
    }

    extern "C-unwind" fn should_localize(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
    ) -> Bool {
        Bool::NO
    }

    extern "C-unwind" fn dock_menu(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
    ) -> *mut AnyObject {
        DOCK_MENU.get().map_or(std::ptr::null_mut(), |menu| {
            Retained::as_ptr(&menu.0).cast_mut()
        })
    }

    let Some(delegate_cls) = AnyClass::get(DELEGATE) else {
        return;
    };

    type ActionImp = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
    type ReopenImp = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, Bool) -> Bool;
    type LocalizeImp = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool;
    type DockImp = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject;

    let reopen_types = CString::new(format!("{0}@:@{0}", Bool::ENCODING)).unwrap_or_default();
    let localize_types = CString::new(format!("{}@:@", Bool::ENCODING)).unwrap_or_default();

    // SAFETY: 所有函数指针签名均与传入的 Objective-C 类型编码严格一致。
    unsafe {
        add_raw_method(
            delegate_cls,
            Sel::register(MENU_ACTION),
            std::mem::transmute::<ActionImp, Imp>(menu_command),
            c"v@:@",
        );
        add_raw_method(
            delegate_cls,
            sel!(applicationShouldHandleReopen:hasVisibleWindows:),
            std::mem::transmute::<ReopenImp, Imp>(should_reopen),
            &reopen_types,
        );
        add_raw_method(
            delegate_cls,
            sel!(applicationShouldAutomaticallyLocalizeKeyEquivalents:),
            std::mem::transmute::<LocalizeImp, Imp>(should_localize),
            &localize_types,
        );
        add_raw_method(
            delegate_cls,
            sel!(applicationDockMenu:),
            std::mem::transmute::<DockImp, Imp>(dock_menu),
            c"@@:@",
        );

        build_main_menu();
    }
}

/// 禁止系统在透明标题栏区域直接劫持按下拖动窗口，使顶栏标签可自由拖动排序。
///
/// 顶栏空白处的窗口拖动由 `TincApp` 主动调用 `window.drag_window()` 处理。
pub fn keep_title_bar_drags(window: &Window) {
    type CanMoveWindow = extern "C-unwind" fn(*mut AnyObject, Sel) -> Bool;

    extern "C-unwind" fn cannot_move_window(_this: *mut AnyObject, _cmd: Sel) -> Bool {
        Bool::NO
    }

    let Some(view) = ns_view(window) else {
        return;
    };
    let types = CString::new(format!("{}@:", Bool::ENCODING)).unwrap_or_default();
    // SAFETY: `CanMoveWindow` 签名与类型编码（返回 BOOL，参数 self、_cmd）一致。
    unsafe {
        let imp = std::mem::transmute::<CanMoveWindow, Imp>(cannot_move_window);
        add_raw_method(view.class(), sel!(mouseDownCanMoveWindow), imp, &types);
    }
}

/// 在窗口逻辑坐标 `(x, y)` 处弹出原生 macOS 右键菜单。
pub fn popup_context_menu(window: &Window, x: f32, y: f32, items: &[Option<ContextItem>]) {
    let entries: Vec<PopupEntry> = items
        .iter()
        .map(|entry| match entry {
            None => PopupEntry::Separator,
            Some(item) => PopupEntry::Item {
                title: item.title.clone(),
                command: item.command,
                enabled: item.enabled,
                checked: false,
            },
        })
        .collect();
    popup_menu(window, x, y, &entries);
}

/// 在窗口逻辑坐标 `(x, y)` 处弹出支持勾选状态与子菜单的原生 macOS 菜单。
pub fn popup_menu(window: &Window, x: f32, y: f32, entries: &[PopupEntry]) {
    let Some(view) = ns_view(window) else {
        return;
    };
    // SAFETY: 在主线程操作 AppKit 公开 API；`view` 在 `window` 存活期间有效。
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let Some(app) = app.as_ref() else {
            return;
        };
        let delegate: *mut AnyObject = msg_send![app, delegate];
        let Some(delegate) = delegate.as_ref() else {
            return;
        };
        let Some(menu) = new_menu("") else {
            return;
        };
        let () = msg_send![&*menu, setAutoenablesItems: false];
        populate_popup_menu(&menu, entries, delegate);
        let point = CGPoint::new(f64::from(x), f64::from(y));
        let _: bool = msg_send![
            &*menu,
            popUpMenuPositioningItem: None::<&AnyObject>,
            atLocation: point,
            inView: view
        ];
    }
}

unsafe fn populate_popup_menu(
    menu: &AnyObject,
    entries: &[PopupEntry],
    delegate: &AnyObject,
) {
    // SAFETY: 调用方保证 `menu` 与 `delegate` 在主线程有效。
    unsafe {
        for entry in entries {
            match entry {
                PopupEntry::Separator => add_separator(menu),
                PopupEntry::Item {
                    title,
                    command,
                    enabled,
                    checked,
                } => {
                    let (key, mask) = shortcut_for(*command);
                    if let Some(mi) =
                        add_cmd_item(menu, title, *command, key, mask, delegate)
                    {
                        let () = msg_send![&*mi, setEnabled: *enabled];
                        if *checked {
                            let () = msg_send![&*mi, setState: 1isize];
                        }
                    }
                }
                PopupEntry::Submenu { title, items } => {
                    if let Some(sub) = new_menu(title) {
                        let () = msg_send![&*sub, setAutoenablesItems: false];
                        populate_popup_menu(&sub, items, delegate);
                        append_submenu(menu, title, &sub);
                    }
                }
            }
        }
    }
}

/// 弹出原生 macOS 目录选择器，返回用户选择的本地目录路径。
pub fn pick_folder(initial: Option<&Path>) -> Option<PathBuf> {
    // SAFETY: 主线程调用 AppKit `NSOpenPanel` 公开 API；`NSModalResponseOK == 1`。
    unsafe {
        let panel: *mut AnyObject = msg_send![class!(NSOpenPanel), openPanel];
        let panel = panel.as_ref()?;
        let () = msg_send![panel, setCanChooseFiles: false];
        let () = msg_send![panel, setCanChooseDirectories: true];
        let () = msg_send![panel, setAllowsMultipleSelection: false];
        let () = msg_send![panel, setCanCreateDirectories: true];
        if let Some(dir) = initial.filter(|p| p.is_dir())
            && let Some(ns_dir) = ns_string(&dir.to_string_lossy())
        {
            let url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: &*ns_dir];
            if !url.is_null() {
                let () = msg_send![panel, setDirectoryURL: url];
            }
        }
        let response: isize = msg_send![panel, runModal];
        if response != 1 {
            return None;
        }
        let url: *mut AnyObject = msg_send![panel, URL];
        files::url_path(url.as_ref()?)
    }
}

/// 返回命令对应的标准菜单快捷键 `(keyEquivalent, modifierMask)`。
fn shortcut_for(command: MenuCommand) -> (&'static str, usize) {
    match command {
        MenuCommand::Settings => (",", MOD_COMMAND),
        MenuCommand::NewTab => ("t", MOD_COMMAND),
        MenuCommand::NewWindow => ("n", MOD_COMMAND),
        MenuCommand::SplitRight => ("d", MOD_COMMAND),
        MenuCommand::ClosePane | MenuCommand::CloseTab(_) => ("w", MOD_COMMAND),
        MenuCommand::CloseWindow => ("w", MOD_COMMAND | MOD_SHIFT),
        MenuCommand::Copy => ("c", MOD_COMMAND),
        MenuCommand::Paste => ("v", MOD_COMMAND),
        MenuCommand::SelectAll => ("a", MOD_COMMAND),
        MenuCommand::Find => ("f", MOD_COMMAND),
        MenuCommand::Clear => ("k", MOD_COMMAND),
        MenuCommand::ZoomIn => ("=", MOD_COMMAND),
        MenuCommand::ZoomOut => ("-", MOD_COMMAND),
        MenuCommand::ZoomReset => ("0", MOD_COMMAND),
        MenuCommand::PrevTab => ("[", MOD_COMMAND | MOD_SHIFT),
        MenuCommand::NextTab => ("]", MOD_COMMAND | MOD_SHIFT),
        MenuCommand::PrevPane => ("[", MOD_COMMAND),
        MenuCommand::NextPane => ("]", MOD_COMMAND),
        MenuCommand::PrevBlock => ("\u{F700}", MOD_COMMAND),
        MenuCommand::NextBlock => ("\u{F701}", MOD_COMMAND),
        MenuCommand::FoldOutput => ("[", MOD_COMMAND | MOD_OPTION),
        MenuCommand::UnfoldOutput => ("]", MOD_COMMAND | MOD_OPTION),
        MenuCommand::NextAttention => (".", MOD_COMMAND | MOD_SHIFT),
        MenuCommand::Shortcuts
        | MenuCommand::About
        | MenuCommand::RenameTab(_)
        | MenuCommand::NewTabWithShell(_)
        | MenuCommand::CopyCommand(_)
        | MenuCommand::CopyOutput(_)
        | MenuCommand::RerunCommand(_)
        | MenuCommand::UiFontDefault
        | MenuCommand::UiFont(_)
        | MenuCommand::UiFallbackFont(_)
        | MenuCommand::TermFontDefault
        | MenuCommand::TermFont(_)
        | MenuCommand::TermFallbackFont(_)
        | MenuCommand::DefaultShellSystem
        | MenuCommand::DefaultShell(_)
        | MenuCommand::StartFolderDefault
        | MenuCommand::StartFolderChoose
        | MenuCommand::AttachHcMenu
        | MenuCommand::AttachHcTerminal(_)
        | MenuCommand::CopyHcAddress(_)
        | MenuCommand::RemoteHcMachinesMenu
        | MenuCommand::NewHcTabOnMachine(_)
        | MenuCommand::ConnectSshHost(_) => ("", 0),
    }
}

/// 构建完整顶部菜单栏与程序坞菜单。
///
/// # Safety
///
/// 只能在主线程调用，且 `MENU_ACTION` 已注册在应用委托类上。
unsafe fn build_main_menu() {
    // SAFETY: 全部为 AppKit 主线程公开 API，指针均判空后使用。
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let Some(app) = app.as_ref() else {
            return;
        };
        let delegate: *mut AnyObject = msg_send![app, delegate];
        let main_menu: *mut AnyObject = msg_send![app, mainMenu];
        let (Some(delegate), Some(main_menu)) = (delegate.as_ref(), main_menu.as_ref()) else {
            return;
        };

        // 1. 本地化「Tinc」应用菜单并在「关于」后插入「设置… ⌘,」。
        let app_item: *mut AnyObject = msg_send![main_menu, itemAtIndex: 0isize];
        if let Some(app_item) = app_item.as_ref() {
            let app_menu: *mut AnyObject = msg_send![app_item, submenu];
            if let Some(app_menu) = app_menu.as_ref() {
                localize_app_menu(app_menu, app);
                if let Some(settings) =
                    make_cmd_item("设置…", MenuCommand::Settings, ",", MOD_COMMAND, delegate)
                {
                    let count: isize = msg_send![app_menu, numberOfItems];
                    let index = count.min(2);
                    let () = msg_send![app_menu, insertItem: &*settings, atIndex: index];
                    let sep: *mut AnyObject = msg_send![class!(NSMenuItem), separatorItem];
                    if let Some(sep) = sep.as_ref() {
                        let () = msg_send![app_menu, insertItem: sep, atIndex: index + 1];
                    }
                }
            }
        }

        // 2. 「Shell」菜单。
        if let Some(menu) = new_menu("Shell") {
            add_cmd_item(&menu, "新建标签", MenuCommand::NewTab, "t", MOD_COMMAND, delegate);
            add_cmd_item(&menu, "新建窗口", MenuCommand::NewWindow, "n", MOD_COMMAND, delegate);
            add_cmd_item(&menu, "向右拆分终端", MenuCommand::SplitRight, "d", MOD_COMMAND, delegate);
            add_cmd_item(&menu, "附加到 herdr-core 终端…", MenuCommand::AttachHcMenu, "", 0, delegate);
            add_cmd_item(
                &menu,
                "在远程 herdr-core 机器新建终端…",
                MenuCommand::RemoteHcMachinesMenu,
                "",
                0,
                delegate,
            );
            add_separator(&menu);
            add_cmd_item(&menu, "关闭窗格", MenuCommand::ClosePane, "w", MOD_COMMAND, delegate);
            add_cmd_item(
                &menu,
                "关闭窗口",
                MenuCommand::CloseWindow,
                "w",
                MOD_COMMAND | MOD_SHIFT,
                delegate,
            );
            append_submenu(main_menu, "Shell", &menu);
        }

        // 3. 「编辑」菜单。
        if let Some(menu) = new_menu("编辑") {
            add_cmd_item(&menu, "复制", MenuCommand::Copy, "c", MOD_COMMAND, delegate);
            add_cmd_item(&menu, "粘贴", MenuCommand::Paste, "v", MOD_COMMAND, delegate);
            add_cmd_item(&menu, "全选", MenuCommand::SelectAll, "a", MOD_COMMAND, delegate);
            add_separator(&menu);
            add_cmd_item(&menu, "查找…", MenuCommand::Find, "f", MOD_COMMAND, delegate);
            add_cmd_item(&menu, "清屏", MenuCommand::Clear, "k", MOD_COMMAND, delegate);
            add_separator(&menu);
            add_responder_item(&menu, "开始听写…", sel!(startDictation:), "", 0);
            add_responder_item(
                &menu,
                "表情与符号",
                sel!(orderFrontCharacterPalette:),
                " ",
                MOD_CONTROL | MOD_COMMAND,
            );
            append_submenu(main_menu, "编辑", &menu);
        }

        // 4. 「视图」菜单。
        if let Some(menu) = new_menu("视图") {
            add_cmd_item(&menu, "放大", MenuCommand::ZoomIn, "=", MOD_COMMAND, delegate);
            add_cmd_item(&menu, "缩小", MenuCommand::ZoomOut, "-", MOD_COMMAND, delegate);
            add_cmd_item(&menu, "实际大小", MenuCommand::ZoomReset, "0", MOD_COMMAND, delegate);
            add_separator(&menu);
            add_cmd_item(
                &menu,
                "上一个标签",
                MenuCommand::PrevTab,
                "[",
                MOD_COMMAND | MOD_SHIFT,
                delegate,
            );
            add_cmd_item(
                &menu,
                "下一个标签",
                MenuCommand::NextTab,
                "]",
                MOD_COMMAND | MOD_SHIFT,
                delegate,
            );
            add_cmd_item(&menu, "上一个窗格", MenuCommand::PrevPane, "[", MOD_COMMAND, delegate);
            add_cmd_item(&menu, "下一个窗格", MenuCommand::NextPane, "]", MOD_COMMAND, delegate);
            add_cmd_item(
                &menu,
                "跳到需要关注的终端",
                MenuCommand::NextAttention,
                ".",
                MOD_COMMAND | MOD_SHIFT,
                delegate,
            );
            add_separator(&menu);
            add_cmd_item(
                &menu,
                "上一个命令",
                MenuCommand::PrevBlock,
                "\u{F700}",
                MOD_COMMAND,
                delegate,
            );
            add_cmd_item(
                &menu,
                "下一个命令",
                MenuCommand::NextBlock,
                "\u{F701}",
                MOD_COMMAND,
                delegate,
            );
            add_cmd_item(
                &menu,
                "折叠输出",
                MenuCommand::FoldOutput,
                "[",
                MOD_COMMAND | MOD_OPTION,
                delegate,
            );
            add_cmd_item(
                &menu,
                "展开输出",
                MenuCommand::UnfoldOutput,
                "]",
                MOD_COMMAND | MOD_OPTION,
                delegate,
            );
            append_submenu(main_menu, "视图", &menu);
        }

        // 5. 「窗口」菜单（交给 AppKit 自动维护窗口列表）。
        if let Some(menu) = new_menu("窗口") {
            add_responder_item(
                &menu,
                "进入全屏幕",
                sel!(toggleFullScreen:),
                "f",
                MOD_CONTROL | MOD_COMMAND,
            );
            add_responder_item(&menu, "最小化", sel!(performMiniaturize:), "m", MOD_COMMAND);
            add_responder_item(&menu, "缩放", sel!(performZoom:), "", 0);
            add_separator(&menu);
            add_responder_item(&menu, "全部前置", sel!(arrangeInFront:), "", 0);
            append_submenu(main_menu, "窗口", &menu);
            let () = msg_send![app, setWindowsMenu: &*menu];
        }

        // 6. 「帮助」菜单。
        if let Some(menu) = new_menu("帮助") {
            add_cmd_item(&menu, "快捷键…", MenuCommand::Shortcuts, "", 0, delegate);
            add_cmd_item(&menu, "关于 Tinc", MenuCommand::About, "", 0, delegate);
            append_submenu(main_menu, "帮助", &menu);
            let () = msg_send![app, setHelpMenu: &*menu];
        }

        // 7. 程序坞菜单：「新建窗口」。
        if let Some(dock) = new_menu("") {
            add_cmd_item(&dock, "新建窗口", MenuCommand::NewWindow, "", 0, delegate);
            let _ = DOCK_MENU.set(DockMenu(dock));
        }
    }
}

unsafe fn localize_app_menu(app_menu: &AnyObject, app: &AnyObject) {
    // SAFETY: 在主线程遍历 `winit` 默认生成的应用菜单并替换标题。
    unsafe {
        let services: *mut AnyObject = msg_send![app, servicesMenu];
        let count: isize = msg_send![app_menu, numberOfItems];
        for i in 0..count {
            let item: *mut AnyObject = msg_send![app_menu, itemAtIndex: i];
            let Some(item) = item.as_ref() else {
                continue;
            };
            let submenu: *mut AnyObject = msg_send![item, submenu];
            let action: Option<Sel> = msg_send![item, action];
            let title = if !submenu.is_null() && submenu == services {
                Some("服务")
            } else {
                match action.and_then(|s| s.name().to_str().ok()) {
                    Some("orderFrontStandardAboutPanel:") => Some("关于 Tinc"),
                    Some("hide:") => Some("隐藏 Tinc"),
                    Some("hideOtherApplications:") => Some("隐藏其他"),
                    Some("unhideAllApplications:") => Some("全部显示"),
                    Some("terminate:") => Some("退出 Tinc"),
                    _ => None,
                }
            };
            if let Some(title) = title.and_then(ns_string) {
                let () = msg_send![item, setTitle: &*title];
            }
        }
    }
}

unsafe fn append_submenu(main_menu: &AnyObject, title: &str, submenu: &AnyObject) {
    let (Some(title), Some(empty)) = (ns_string(title), ns_string("")) else {
        return;
    };
    // SAFETY: AppKit 公开 API，`NSMenuItem` 加入 `main_menu` 后由菜单栏持有。
    unsafe {
        let heading: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSMenuItem), alloc];
        let heading: Retained<AnyObject> = msg_send![
            heading,
            initWithTitle: &*title,
            action: None::<Sel>,
            keyEquivalent: &*empty
        ];
        let () = msg_send![&*heading, setSubmenu: submenu];
        let () = msg_send![main_menu, addItem: &*heading];
    }
}

unsafe fn add_separator(menu: &AnyObject) {
    // SAFETY: `separatorItem` 返回自动释放的标准分隔线菜单项。
    unsafe {
        let sep: *mut AnyObject = msg_send![class!(NSMenuItem), separatorItem];
        if let Some(sep) = sep.as_ref() {
            let () = msg_send![menu, addItem: sep];
        }
    }
}

unsafe fn make_cmd_item(
    title: &str,
    command: MenuCommand,
    key: &str,
    mask: usize,
    target: &AnyObject,
) -> Option<Retained<AnyObject>> {
    let title = ns_string(title)?;
    let key = ns_string(key)?;
    // SAFETY: 创建独立的 `NSMenuItem` 并绑定到应用委托上的统一动作。
    unsafe {
        let item: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSMenuItem), alloc];
        let item: Retained<AnyObject> = msg_send![
            item,
            initWithTitle: &*title,
            action: Sel::register(MENU_ACTION),
            keyEquivalent: &*key
        ];
        if mask != 0 {
            let () = msg_send![&*item, setKeyEquivalentModifierMask: mask];
        }
        let () = msg_send![&*item, setTag: command.to_tag()];
        let () = msg_send![&*item, setTarget: target];
        Some(item)
    }
}

unsafe fn add_cmd_item(
    menu: &AnyObject,
    title: &str,
    command: MenuCommand,
    key: &str,
    mask: usize,
    target: &AnyObject,
) -> Option<Retained<AnyObject>> {
    // SAFETY: 调用方保证 `menu` 和 `target` 在主线程有效。
    unsafe {
        let item = make_cmd_item(title, command, key, mask, target)?;
        let () = msg_send![menu, addItem: &*item];
        Some(item)
    }
}

unsafe fn add_responder_item(
    menu: &AnyObject,
    title: &str,
    action: Sel,
    key: &str,
    mask: usize,
) {
    let (Some(title), Some(key)) = (ns_string(title), ns_string(key)) else {
        return;
    };
    // SAFETY: 目标为 nil，由 AppKit 沿响应链派发给当前窗口或应用。
    unsafe {
        let item: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSMenuItem), alloc];
        let item: Retained<AnyObject> = msg_send![
            item,
            initWithTitle: &*title,
            action: action,
            keyEquivalent: &*key
        ];
        if mask != 0 {
            let () = msg_send![&*item, setKeyEquivalentModifierMask: mask];
        }
        let () = msg_send![menu, addItem: &*item];
    }
}

unsafe fn new_menu(title: &str) -> Option<Retained<AnyObject>> {
    let title = ns_string(title)?;
    // SAFETY: 分配并初始化 `NSMenu`。
    unsafe {
        let menu: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSMenu), alloc];
        let menu: Retained<AnyObject> = msg_send![menu, initWithTitle: &*title];
        Some(menu)
    }
}

fn ns_view(window: &Window) -> Option<&AnyObject> {
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: `window` 存活期间其 `NSView` 保持有效，且仅在主线程访问。
    Some(unsafe { handle.ns_view.cast().as_ref() })
}

fn ns_window(window: &Window) -> Option<&AnyObject> {
    let view = ns_view(window)?;
    // SAFETY: `view` 来自存活的 winit 窗口，`window` 为 `NSView` 公开属性，仅主线程访问。
    unsafe {
        let win: *mut AnyObject = msg_send![view, window];
        win.as_ref()
    }
}

/// 处理双击顶栏：按系统「连按窗口标题栏」偏好（`AppleActionOnDoubleClick`）缩放或最小化窗口。
///
/// 通过 `performSelector:withObject:afterDelay:0.0` 在当前事件回调返回后开始动画，避免阻塞
/// `winit` 的逐帧重绘派发。
pub fn title_bar_double_click(window: &Window) {
    let action = match action_on_double_click().as_deref() {
        Some("Minimize") => sel!(miniaturize:),
        Some("None") => return,
        _ => sel!(zoom:),
    };
    let Some(ns_window) = ns_window(window) else {
        return;
    };
    // SAFETY: `ns_window` 为主线程上有效的 `NSWindow`；`zoom:` / `miniaturize:` 为公开动作方法。
    unsafe {
        let sender: *mut AnyObject = std::ptr::null_mut();
        let () = msg_send![
            ns_window,
            performSelector: action,
            withObject: sender,
            afterDelay: 0.0f64
        ];
    }
}

fn action_on_double_click() -> Option<String> {
    // SAFETY: `NSUserDefaults.standardUserDefaults` 与 `NSString` 类方法为公开 API。
    unsafe {
        let defaults: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
        let defaults = defaults.as_ref()?;
        let key = ns_string("AppleActionOnDoubleClick")?;
        let value: *mut AnyObject = msg_send![defaults, stringForKey: &*key];
        files::rust_string(value.as_ref()?)
    }
}

/// 用户是否在系统辅助功能中开启了「减弱动态效果」。
pub fn reduce_motion() -> bool {
    // SAFETY: `NSWorkspace.sharedWorkspace` 与 `accessibilityDisplayShouldReduceMotion` 为公开 API。
    unsafe {
        let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        workspace
            .as_ref()
            .is_some_and(|w| msg_send![w, accessibilityDisplayShouldReduceMotion])
    }
}

/// 窗口模式下将红绿灯按钮垂直居中放入高 `bar_height`（逻辑像素）的顶栏中，返回最后一个按钮右边缘
/// 距窗口左边缘的距离（逻辑像素）；全屏模式下跳过调整并返回 `Some(0.0)`。
pub fn place_traffic_lights(
    window: &Window,
    bar_height: f64,
    left: f64,
    zoom: f64,
) -> Option<f32> {
    const STYLE_FULL_SCREEN: usize = 1 << 14;
    const BUTTONS: [usize; 3] = [0, 1, 2];

    let ns_window = ns_window(window)?;
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    // SAFETY: `ns_window` 为主线程上有效的 `NSWindow`，所有方法均为 AppKit 公开视图布局接口。
    unsafe {
        let style: usize = msg_send![ns_window, styleMask];
        if style & STYLE_FULL_SCREEN != 0 {
            return Some(0.0);
        }
        let buttons = BUTTONS.map(|kind| {
            let button: *mut AnyObject = msg_send![ns_window, standardWindowButton: kind];
            button.as_ref()
        });
        let [Some(close), Some(minimize), Some(maximize)] = buttons else {
            return None;
        };
        let container = titlebar_container(close)?;

        let (scaled_bar, scaled_left) = (bar_height * zoom, left * zoom);
        let window_frame: CGRect = msg_send![ns_window, frame];
        let mut frame: CGRect = msg_send![container, frame];
        frame.size.height = scaled_bar;
        frame.origin.y = window_frame.size.height - scaled_bar;
        let () = msg_send![container, setFrame: frame];

        let close_frame: CGRect = msg_send![close, frame];
        let minimize_frame: CGRect = msg_send![minimize, frame];
        let spacing = minimize_frame.origin.x - close_frame.origin.x;

        let mut end = scaled_left;
        for (i, button) in [close, minimize, maximize].into_iter().enumerate() {
            let size: CGRect = msg_send![button, frame];
            let origin = CGPoint::new(
                scaled_left + i as f64 * spacing,
                ((scaled_bar - size.size.height) / 2.0).round(),
            );
            let () = msg_send![button, setFrameOrigin: origin];
            end = origin.x + size.size.width;
        }
        Some((end / zoom) as f32)
    }
}

unsafe fn titlebar_container(view: &AnyObject) -> Option<&AnyObject> {
    let mut current = view;
    for _ in 0..4 {
        // SAFETY: 调用方保证 `view` 为主线程上有效的 `NSView`。
        let parent: *mut AnyObject = unsafe { msg_send![current, superview] };
        current = unsafe { parent.as_ref()? };
        if current
            .class()
            .name()
            .to_bytes()
            .ends_with(b"TitlebarContainerView")
        {
            return Some(current);
        }
    }
    None
}

unsafe fn add_raw_method(class: &AnyClass, sel: Sel, imp: Imp, types: &CStr) -> bool {
    let class = (class as *const AnyClass).cast_mut();
    // SAFETY: 由调用方保证 `imp` 与 `types` 签名匹配。
    unsafe { ffi::class_addMethod(class, sel, imp, types.as_ptr()).as_bool() }
}

/// `NSRange`（`<Foundation/NSRange.h>`）：起点和长度。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NSRange {
    location: usize,
    length: usize,
}

// SAFETY: `NSRange` 与 `<Foundation/NSRange.h>` 声明布局一致（两个 `NSUInteger`）。
unsafe impl objc2::encode::Encode for NSRange {
    const ENCODING: objc2::encode::Encoding =
        objc2::encode::Encoding::Struct("_NSRange", &[usize::ENCODING, usize::ENCODING]);
}

// SAFETY: 指向 `NSRange` 的指针按指针编码。
unsafe impl objc2::encode::RefEncode for NSRange {
    const ENCODING_REF: objc2::encode::Encoding =
        objc2::encode::Encoding::Pointer(&<Self as objc2::encode::Encode>::ENCODING);
}

/// 直接零拷贝挂载 `winc-app` 的 macOS 字符串与路径转换模块。
#[path = "../../winc-app/src/macos/files.rs"]
#[allow(dead_code)]
mod files;

use files::ns_string;

/// 直接零拷贝挂载 `winc-app` 的 macOS 输入法与字符面板挂钩模块。
#[path = "../../winc-app/src/macos/text_input.rs"]
mod text_input;

pub use text_input::with_inserted_text;

/// 直接零拷贝挂载 `winc-app` 的 macOS `CADisplayLink`（VSync 60–120Hz）模块。
#[path = "../../winc-app/src/macos/display_link.rs"]
mod display_link;

pub use display_link::DisplayLink;

static SELECTED_RANGE_HOOKED: OnceLock<()> = OnceLock::new();

/// 覆盖 `winit` 默认返回 `{NSNotFound, 0}` 的 `selectedRange`，改为返回 `{0, 0}`，
/// 使 macOS 系统听写识别到有效插入点并向视图派发听写文本。
fn install_selected_range_hook(class: &AnyClass) {
    type SelectedRange = extern "C-unwind" fn(*mut AnyObject, Sel) -> NSRange;

    extern "C-unwind" fn selected_range(_this: *mut AnyObject, _cmd: Sel) -> NSRange {
        NSRange {
            location: 0,
            length: 0,
        }
    }

    SELECTED_RANGE_HOOKED.get_or_init(|| {
        // SAFETY: `class` 为有效的 `WinitView` 类对象；`selectedRange` 签名与 `SelectedRange`
        // 一致（返回 `NSRange`，参数为 `self` 和 `_cmd`），与 `Imp` 同为 `extern "C-unwind"` 函数指针。
        unsafe {
            let method = ffi::class_getInstanceMethod(class, sel!(selectedRange));
            if !method.is_null() {
                let imp = std::mem::transmute::<SelectedRange, Imp>(selected_range);
                let _ = ffi::method_setImplementation(method, imp);
            }
        }
    });
}

/// 截获内容视图的按键与输入法提交，补足 `winit` 对系统字符面板（Emoji）、系统听写与输入法直出文字的处理。
pub fn hook_text_input(
    window: &Arc<Window>,
    on_text: impl Fn(String) + Send + Sync + 'static,
) {
    if let Some(view) = ns_view(window) {
        install_selected_range_hook(view.class());
    }
    text_input::hook_text_input(
        window,
        crate::winc::WindowProxy::new(move |crate::app::UserEvent::NativeText(text)| on_text(text)),
    );
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageSourceCreateWithURL(
        url: *const AnyObject,
        options: *const AnyObject,
    ) -> *mut AnyObject;
    fn CGImageSourceCreateImageAtIndex(
        isrc: *const AnyObject,
        index: usize,
        options: *const AnyObject,
    ) -> *mut AnyObject;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageGetWidth(image: *const AnyObject) -> usize;
    fn CGImageGetHeight(image: *const AnyObject) -> usize;
    fn CGImageRelease(image: *const AnyObject);
    fn CGColorSpaceCreateDeviceRGB() -> *mut AnyObject;
    fn CGColorSpaceRelease(space: *const AnyObject);
    fn CGBitmapContextCreate(
        data: *mut u8,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *const AnyObject,
        bitmap_info: u32,
    ) -> *mut AnyObject;
    fn CGContextSetInterpolationQuality(ctx: *mut AnyObject, quality: i32);
    fn CGContextDrawImage(ctx: *mut AnyObject, rect: CGRect, image: *const AnyObject);
    fn CGContextRelease(ctx: *mut AnyObject);
}

/// 使用 macOS 原生 `ImageIO` + `CoreGraphics` 解码本地图片（PNG/JPEG/WebP/HEIC/GIF/TIFF 等）
/// 并高质量缩放到 `(max_w, max_h)` 边界内，返回直通 RGBA8 像素数据。
///
/// 当 `max_w == 0 || max_h == 0` 时按原始分辨率解码（上限 4096 像素）。
pub fn decode_image_rgba(
    path: &Path,
    max_w: u32,
    max_h: u32,
) -> Result<crate::app::preview::DecodedImage, String> {
    const MAX_DIM: u32 = 4096;
    // kCGImageAlphaPremultipliedLast (1) | kCGBitmapByteOrder32Big (4 << 12) => RGBA8 字节序。
    const BITMAP_INFO_RGBA: u32 = 1 | (4 << 12);
    const INTERPOLATION_HIGH: i32 = 3;

    let path_str = path.to_string_lossy();
    let ns_path = ns_string(&path_str).ok_or_else(|| "图片路径包含非法字符".to_owned())?;

    // SAFETY: 全部使用 macOS Foundation / ImageIO / CoreGraphics 公开 C/ObjC API，
    // 每个 Create 返回的 CF/CG 对象均在作用域结束前成对 Release。
    unsafe {
        let url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: &*ns_path];
        if url.is_null() {
            return Err("无法构造图片文件 URL".to_owned());
        }
        let source = CGImageSourceCreateWithURL(url.cast_const(), std::ptr::null());
        if source.is_null() {
            return Err("无法打开图片文件".to_owned());
        }
        let cg_img = CGImageSourceCreateImageAtIndex(source.cast_const(), 0, std::ptr::null());
        CFRelease(source.cast_const());
        if cg_img.is_null() {
            return Err("不支持的图片格式或文件已损坏".to_owned());
        }

        let orig_w = CGImageGetWidth(cg_img.cast_const()) as u32;
        let orig_h = CGImageGetHeight(cg_img.cast_const()) as u32;
        if orig_w == 0 || orig_h == 0 {
            CGImageRelease(cg_img.cast_const());
            return Err("图片尺寸无效".to_owned());
        }

        let (bound_w, bound_h) = if max_w == 0 || max_h == 0 {
            (orig_w.min(MAX_DIM), orig_h.min(MAX_DIM))
        } else {
            (max_w.min(MAX_DIM), max_h.min(MAX_DIM))
        };
        let scale = (f64::from(bound_w) / f64::from(orig_w))
            .min(f64::from(bound_h) / f64::from(orig_h));
        let dst_w = ((f64::from(orig_w) * scale).round() as u32).clamp(1, MAX_DIM);
        let dst_h = ((f64::from(orig_h) * scale).round() as u32).clamp(1, MAX_DIM);

        let bytes_per_row = (dst_w as usize) * 4;
        let mut rgba = vec![0u8; bytes_per_row * (dst_h as usize)];
        let color_space = CGColorSpaceCreateDeviceRGB();
        if color_space.is_null() {
            CGImageRelease(cg_img.cast_const());
            return Err("无法创建 RGB 色彩空间".to_owned());
        }
        let ctx = CGBitmapContextCreate(
            rgba.as_mut_ptr(),
            dst_w as usize,
            dst_h as usize,
            8,
            bytes_per_row,
            color_space.cast_const(),
            BITMAP_INFO_RGBA,
        );
        CGColorSpaceRelease(color_space.cast_const());
        if ctx.is_null() {
            CGImageRelease(cg_img.cast_const());
            return Err("无法创建位图渲染上下文".to_owned());
        }
        CGContextSetInterpolationQuality(ctx, INTERPOLATION_HIGH);
        let rect = CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(f64::from(dst_w), f64::from(dst_h)),
        );
        CGContextDrawImage(ctx, rect, cg_img.cast_const());
        CGContextRelease(ctx);
        CGImageRelease(cg_img.cast_const());

        // CoreGraphics 输出预乘 RGBA8，转换为直通 RGBA8 供 `cpui-render` `frame.pixels` 正确混合透明通道。
        for px in rgba.chunks_exact_mut(4) {
            let a = px[3];
            if a > 0 && a < 255 {
                let a_u32 = u32::from(a);
                px[0] = ((u32::from(px[0]) * 255 + a_u32 / 2) / a_u32).min(255) as u8;
                px[1] = ((u32::from(px[1]) * 255 + a_u32 / 2) / a_u32).min(255) as u8;
                px[2] = ((u32::from(px[2]) * 255 + a_u32 / 2) / a_u32).min(255) as u8;
            }
        }

        Ok(crate::app::preview::DecodedImage {
            width: dst_w,
            height: dst_h,
            orig_width: orig_w,
            orig_height: orig_h,
            rgba,
        })
    }
}

/// 使用 macOS 原生 `NSPasteboard` + `NSImage` 将本地图片复制到系统剪贴板（零额外依赖）。
pub fn copy_image_to_clipboard(path: &Path) -> bool {
    let path_str = path.to_string_lossy();
    let Some(ns_path) = ns_string(&path_str) else {
        return false;
    };
    // SAFETY: 主线程调用 AppKit `NSImage` 与 `NSPasteboard` 公开 API。
    unsafe {
        let alloc: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSImage), alloc];
        let image: Option<Retained<AnyObject>> = msg_send![alloc, initWithContentsOfFile: &*ns_path];
        let Some(image) = image else {
            return false;
        };
        let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        let Some(pb) = pb.as_ref() else {
            return false;
        };
        let _: isize = msg_send![pb, clearContents];
        let objects: *mut AnyObject = msg_send![class!(NSArray), arrayWithObject: &*image];
        if objects.is_null() {
            return false;
        }
        let ok: Bool = msg_send![pb, writeObjects: objects];
        ok.as_bool()
    }
}
