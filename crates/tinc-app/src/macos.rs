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
use objc2_core_foundation::CGPoint;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

use crate::menu::{ContextItem, MenuCommand};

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
        for entry in items {
            match entry {
                None => add_separator(&menu),
                Some(item) => {
                    let (key, mask) = shortcut_for(item.command);
                    if let Some(mi) =
                        add_cmd_item(&menu, &item.title, item.command, key, mask, delegate)
                    {
                        let () = msg_send![&*mi, setEnabled: item.enabled];
                    }
                }
            }
        }
        let point = CGPoint::new(f64::from(x), f64::from(y));
        let _: bool = msg_send![
            &*menu,
            popUpMenuPositioningItem: None::<&AnyObject>,
            atLocation: point,
            inView: view
        ];
    }
}

/// 弹出原生 macOS 确认框，防止在未开启括号粘贴模式时误执行多行粘贴内容。
pub fn confirm_paste(lines: usize) -> bool {
    let Some(title) = ns_string("确认粘贴多行内容？") else {
        return true;
    };
    let body = format!("剪贴板内容包含 {lines} 行，直接粘贴到终端可能会立即执行其中的命令。");
    let Some(info) = ns_string(&body) else {
        return true;
    };
    let (Some(ok), Some(cancel)) = (ns_string("粘贴"), ns_string("取消")) else {
        return true;
    };
    // SAFETY: 主线程调用 AppKit `NSAlert` 公开 API；`NSAlertFirstButtonReturn == 1000`。
    unsafe {
        let alert: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSAlert), alloc];
        let alert: Retained<AnyObject> = msg_send![alert, init];
        let () = msg_send![&*alert, setMessageText: &*title];
        let () = msg_send![&*alert, setInformativeText: &*info];
        let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: &*ok];
        let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: &*cancel];
        let response: isize = msg_send![&*alert, runModal];
        response == 1000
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
        MenuCommand::Shortcuts
        | MenuCommand::About
        | MenuCommand::RenameTab(_)
        | MenuCommand::NewTabWithShell(_)
        | MenuCommand::CopyCommand(_)
        | MenuCommand::CopyOutput(_)
        | MenuCommand::RerunCommand(_) => ("", 0),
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
