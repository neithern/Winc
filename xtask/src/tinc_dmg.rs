//! Tinc 独立版 macOS 打包（`cargo xtask tinc-app` / `cargo xtask tinc-dmg`）。

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::dmg::{
    APP_AT, APPLICATIONS_AT, WINDOW, bundle_version, detach, dir_size, dmg_background, load_svg,
    macos_icon, write_icns,
};
use crate::{build_tinc_release, root, run};

/// Tinc 的 macOS 应用标识。
const BUNDLE_ID: &str = "com.deeix.tinc";
/// Tinc 的应用显示名与 dmg 卷名。
const APP_NAME: &str = "Tinc";
/// 应用包目录名。
const APP_BUNDLE: &str = "Tinc.app";
/// `.icns` 文件名（不含扩展名）。
const ICON_NAME: &str = "tinc";
/// 应用图标 SVG 源路径（相对 workspace 根目录）。
const ICON_SOURCE: &str = "crates/tinc-app/assets/icon.svg";

/// 构建 release 版 `tinc` 与 `winc-pty`，组成临时签名的 `target/release/bundle-tinc/Tinc.app`。
///
/// # Errors
///
/// 不在 macOS 上、目标架构不认识、构建或签名失败时返回错误描述。
pub fn app(target: Option<&str>, prebuilt: bool) -> Result<(PathBuf, String), String> {
    if !cfg!(target_os = "macos") {
        return Err("应用包只能在 macOS 上做".into());
    }
    match target {
        None | Some("aarch64-apple-darwin" | "x86_64-apple-darwin") => {}
        Some(other) => {
            return Err(format!(
                "不认识的目标 {other}（aarch64-apple-darwin 或 x86_64-apple-darwin）"
            ));
        }
    }
    if !prebuilt {
        build_tinc_release(target.as_slice())?;
    }
    let io = |e: std::io::Error| e.to_string();
    let release = root().join("target/release");
    let built = target.map_or_else(
        || release.clone(),
        |t| root().join("target").join(t).join("release"),
    );
    let bundle = built.join("bundle-tinc");
    let version = winc_version::VERSION;
    let app = bundle.join(APP_BUNDLE);
    let _ = std::fs::remove_dir_all(&bundle);
    let contents = app.join("Contents");
    std::fs::create_dir_all(contents.join("MacOS")).map_err(io)?;
    std::fs::create_dir_all(contents.join("Resources")).map_err(io)?;

    let helper = contents.join("MacOS/winc-pty");
    std::fs::copy(built.join("tinc"), contents.join("MacOS/tinc")).map_err(io)?;
    std::fs::copy(built.join("winc-pty"), &helper).map_err(io)?;
    std::fs::write(contents.join("Info.plist"), info_plist(version)).map_err(io)?;
    std::fs::write(contents.join("PkgInfo"), "APPL????").map_err(io)?;
    write_services_menu(&contents.join("Resources"))?;

    for name in ["LICENSE", "NOTICE"] {
        std::fs::copy(root().join(name), contents.join("Resources").join(name)).map_err(io)?;
    }

    let picture = load_svg(ICON_SOURCE)?;
    let icon = contents.join("Resources").join(format!("{ICON_NAME}.icns"));
    write_icns(&bundle, ICON_NAME, &icon, |pixels| {
        macos_icon(&picture, pixels)
    })?;

    let (identity, is_dev_id) = resolve_sign_identity();
    sign_item(&helper, &identity, is_dev_id)?;
    sign_item(&app, &identity, is_dev_id)?;
    run(Command::new("codesign")
        .args(["--verify", "--strict", "--deep"])
        .arg(&app))?;
    if identity == "-" {
        println!("已使用临时签名（ad-hoc）签名 Tinc.app");
    } else {
        println!("已使用证书签名 Tinc.app：{identity}");
    }

    Ok((app, version.to_owned()))
}

/// 解析本次打包使用的签名身份：
/// 1. 优先读取 `TINC_SIGN_IDENTITY` 环境变量（可设为 `-` 强制临时签名）；
/// 2. 否则自动在钥匙串中查找有效代码签名证书（优先 `Developer ID Application`，其次 `Apple Development`）；
/// 3. 未找到有效证书时回退为 `-`（ad-hoc 临时签名）。
fn resolve_sign_identity() -> (String, bool) {
    if let Ok(explicit) = std::env::var("TINC_SIGN_IDENTITY") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let is_dev_id = trimmed.contains("Developer ID Application");
            return (trimmed.to_owned(), is_dev_id);
        }
    }
    let Ok(output) = Command::new("security")
        .args(["find-identity", "-v", "-p", "codesigning"])
        .output()
    else {
        return ("-".to_owned(), false);
    };
    if !output.status.success() {
        return ("-".to_owned(), false);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut dev_id = None;
    let mut apple_dev = None;
    for line in stdout.lines() {
        let Some(hash) = line
            .split_whitespace()
            .find(|tok| tok.len() == 40 && tok.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        if line.contains("\"Developer ID Application:") && dev_id.is_none() {
            dev_id = Some(hash.to_owned());
        } else if line.contains("\"Apple Development:") && apple_dev.is_none() {
            apple_dev = Some(hash.to_owned());
        }
    }
    if let Some(hash) = dev_id {
        (hash, true)
    } else if let Some(hash) = apple_dev {
        (hash, false)
    } else {
        ("-".to_owned(), false)
    }
}

/// 对单个可执行文件或 `.app` 包执行 `codesign`。
fn sign_item(target: &Path, identity: &str, hardened_runtime: bool) -> Result<(), String> {
    let mut cmd = Command::new("codesign");
    cmd.args(["--force", "--sign", identity]);
    if hardened_runtime {
        cmd.args(["--options", "runtime", "--timestamp"]);
    }
    cmd.arg(target);
    run(&mut cmd)
}

/// 构建 release 版 `Tinc.app` 并生成压缩的 `.dmg` 安装镜像，只在 macOS 上可用。
///
/// # Errors
///
/// 构建、签名校验或 `hdiutil` 执行失败时返回错误描述。
pub fn dmg(signed: Option<&Path>, output: Option<&Path>) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("dmg 只能在 macOS 上打".into());
    }

    let release = root().join("target/release");
    let io = |e: std::io::Error| e.to_string();
    let bundle = release.join("bundle-tinc");

    let (app, version) = match signed {
        Some(app) => {
            run(Command::new("codesign")
                .args(["--verify", "--strict", "--deep"])
                .arg(app))?;
            (app.to_path_buf(), bundle_version(app)?)
        }
        None => app(None, false)?,
    };
    let arch = tinc_arch(&app)?;
    let icon = app
        .join("Contents/Resources")
        .join(format!("{ICON_NAME}.icns"));

    let work = bundle.join("dmg-work");
    std::fs::create_dir_all(&work).map_err(io)?;
    let background = work.join("background.tiff");
    dmg_background(&work, &background)?;

    let writable = work.join("writable.dmg");
    let megabytes = dir_size(&app).map_err(io)? / 1_048_576 + 16;
    run(Command::new("hdiutil")
        .args(["create", "-quiet", "-fs", "HFS+", "-volname", APP_NAME])
        .args(["-size", &format!("{megabytes}m")])
        .arg(&writable))?;

    let volume = work.join("volume");
    std::fs::create_dir_all(&volume).map_err(io)?;
    run(Command::new("hdiutil")
        .args([
            "attach",
            "-quiet",
            "-readwrite",
            "-noverify",
            "-noautoopen",
            "-nobrowse",
        ])
        .arg("-mountpoint")
        .arg(&volume)
        .arg(&writable))?;

    #[cfg(unix)]
    let filled = fill_volume(&volume, &app, &background, &icon);
    #[cfg(not(unix))]
    let filled: Result<(), String> = {
        let _ = (&background, &icon);
        Ok(())
    };
    detach(&volume)?;
    filled?;

    run(Command::new("hdiutil")
        .args(["resize", "-quiet", "-sectors", "min"])
        .arg(&writable))?;

    let image = output.map_or_else(
        || release.join(format!("tinc-{version}-{arch}.dmg")),
        Path::to_path_buf,
    );
    if let Some(parent) = image.parent() {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    let _ = std::fs::remove_file(&image);
    run(Command::new("hdiutil")
        .args(["convert", "-quiet", "-format", "ULFO", "-o"])
        .arg(&image)
        .arg(&writable))?;
    std::fs::remove_dir_all(&work).map_err(io)?;
    run(Command::new("hdiutil")
        .args(["verify", "-quiet"])
        .arg(&image))?;

    let size = std::fs::metadata(&image).map_err(io)?.len() as f64 / 1_048_576.0;
    println!("{}", app.display());
    println!("{}  {size:.2} MB", image.display());
    Ok(())
}

fn tinc_arch(app: &Path) -> Result<String, String> {
    let output = Command::new("lipo")
        .arg("-archs")
        .arg(app.join("Contents/MacOS/tinc"))
        .output()
        .map_err(|e| format!("无法运行 lipo：{e}"))?;
    if !output.status.success() {
        return Err(format!(
            "lipo 失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let archs: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    Ok(match archs.as_slice() {
        [single] => single.clone(),
        _ => "universal".to_owned(),
    })
}

#[cfg(unix)]
fn fill_volume(volume: &Path, app: &Path, background: &Path, icon: &Path) -> Result<(), String> {
    use crate::dmg::finder::{Plist, Record, Value};
    use crate::dmg::{HAS_CUSTOM_ICON, ICON_SIZE, TEXT_SIZE, TITLE_BAR, WINDOW_AT, set_finder_flags};

    let io = |e: std::io::Error| e.to_string();
    run(Command::new("ditto").arg(app).arg(volume.join(APP_BUNDLE)))?;
    std::os::unix::fs::symlink("/Applications", volume.join("Applications")).map_err(io)?;
    let hidden = volume.join(".background");
    std::fs::create_dir(&hidden).map_err(io)?;
    let picture = hidden.join("background.tiff");
    std::fs::copy(background, &picture).map_err(io)?;
    let volume_icon = volume.join(".VolumeIcon.icns");
    std::fs::copy(icon, &volume_icon).map_err(io)?;
    let never_index = volume.join(".metadata_never_index");
    std::fs::write(&never_index, b"").map_err(io)?;
    set_finder_flags(volume, HAS_CUSTOM_ICON)?;
    run(Command::new("chflags")
        .arg("hidden")
        .arg(&hidden)
        .arg(&volume_icon)
        .arg(&never_index))?;

    let mount_point = format!("/Volumes/{APP_NAME}");
    let alias = crate::dmg::finder::alias(volume, APP_NAME, &mount_point, &picture).map_err(io)?;
    let (x, y) = WINDOW_AT;
    let (w, h) = (WINDOW.0, WINDOW.1 + TITLE_BAR);
    let window = crate::dmg::finder::bplist(&[
        ("ContainerShowSidebar", Plist::Bool(false)),
        ("PreviewPaneVisibility", Plist::Bool(false)),
        ("ShowPathbar", Plist::Bool(false)),
        ("ShowSidebar", Plist::Bool(false)),
        ("ShowStatusBar", Plist::Bool(false)),
        ("ShowTabView", Plist::Bool(false)),
        ("ShowToolbar", Plist::Bool(false)),
        ("SidebarWidth", Plist::Int(0)),
        (
            "WindowBounds",
            Plist::Str(format!("{{{{{x}, {y}}}, {{{w}, {h}}}}}")),
        ),
    ]);
    let view = crate::dmg::finder::bplist(&[
        ("arrangeBy", Plist::Str("none".into())),
        ("backgroundColorBlue", Plist::Real(1.0)),
        ("backgroundColorGreen", Plist::Real(1.0)),
        ("backgroundColorRed", Plist::Real(1.0)),
        ("backgroundImageAlias", Plist::Data(alias)),
        ("backgroundType", Plist::Int(2)),
        ("gridOffsetX", Plist::Real(0.0)),
        ("gridOffsetY", Plist::Real(0.0)),
        ("gridSpacing", Plist::Real(100.0)),
        ("iconSize", Plist::Real(ICON_SIZE)),
        ("labelOnBottom", Plist::Bool(true)),
        ("showIconPreview", Plist::Bool(true)),
        ("showItemInfo", Plist::Bool(false)),
        ("textSize", Plist::Real(TEXT_SIZE)),
        ("viewOptionsVersion", Plist::Int(1)),
    ]);
    let root = |code: &[u8; 4], value| Record {
        name: ".".into(),
        code: *code,
        value,
    };
    let store = crate::dmg::finder::ds_store(vec![
        root(b"bwsp", Value::Blob(window)),
        root(b"icvp", Value::Blob(view)),
        root(b"vstl", Value::Type(*b"icnv")),
        root(b"vSrn", Value::Long(1)),
        Record::icon_at(APP_BUNDLE, APP_AT),
        Record::icon_at("Applications", APPLICATIONS_AT),
    ])?;
    std::fs::write(volume.join(".DS_Store"), store).map_err(io)?;
    let _ = std::fs::remove_dir_all(volume.join(".fseventsd"));
    Ok(())
}

/// 访达「服务」菜单中的服务名，也是 `ServicesMenu.strings` 中各语言译文的键。
const SERVICE_TITLE: &str = "Open in Tinc";

/// 终端可按扩展名识别的脚本与命令文件类型（补足系统未内置 UTI 的脚本扩展名）。
const SHELL_EXTENSIONS: &[&str] = &[
    "bash", "command", "csh", "fish", "ksh", "nu", "sh", "tcsh", "tool", "zsh",
];

/// 写入各语言的服务名（`<语言>.lproj/ServicesMenu.strings`），系统按用户的首选语言显示。
fn write_services_menu(resources: &Path) -> Result<(), String> {
    for (language, title) in [("en", SERVICE_TITLE), ("zh-Hans", "在 Tinc 中打开")] {
        let dir = resources.join(format!("{language}.lproj"));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}：{e}", dir.display()))?;
        let file = dir.join("ServicesMenu.strings");
        std::fs::write(&file, format!("\"{SERVICE_TITLE}\" = \"{title}\";\n"))
            .map_err(|e| format!("{}：{e}", file.display()))?;
    }
    Ok(())
}

/// 生成一项 `CFBundleDocumentTypes` 条目。
fn document_type(name: &str, role: &str, rank: &str, key: &str, values: &[&str]) -> String {
    let values: String = values
        .iter()
        .map(|value| format!("\t\t\t\t<string>{value}</string>\n"))
        .collect();
    format!(
        "\t\t<dict>\n\
         \t\t\t<key>CFBundleTypeName</key>\n\t\t\t<string>{name}</string>\n\
         \t\t\t<key>CFBundleTypeRole</key>\n\t\t\t<string>{role}</string>\n\
         \t\t\t<key>LSHandlerRank</key>\n\t\t\t<string>{rank}</string>\n\
         \t\t\t<key>{key}</key>\n\t\t\t<array>\n{values}\t\t\t</array>\n\
         \t\t</dict>\n"
    )
}

/// 生成 Tinc 的 `CFBundleDocumentTypes`：文件夹、Shell 脚本与 Unix 可执行文件。
///
/// 全部声明为 `Alternate`，不抢占系统终端或编辑器的默认打开方式。
fn document_types() -> String {
    let scripts = [
        "com.apple.terminal.shell-script",
        "public.shell-script",
        "public.unix-executable",
    ];
    [
        document_type(
            "Folder",
            "Shell",
            "Alternate",
            "LSItemContentTypes",
            &["public.folder"],
        ),
        document_type(
            "Shell Script",
            "Shell",
            "Alternate",
            "LSItemContentTypes",
            &scripts,
        ),
        document_type(
            "Shell Script",
            "Shell",
            "Alternate",
            "CFBundleTypeExtensions",
            SHELL_EXTENSIONS,
        ),
    ]
    .concat()
}

fn info_plist(version: &str) -> String {
    let types = document_types();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDocumentTypes</key>
	<array>
{types}	</array>
	<key>CFBundleURLTypes</key>
	<array>
		<dict>
			<key>CFBundleURLName</key>
			<string>{BUNDLE_ID}</string>
			<key>CFBundleURLSchemes</key>
			<array>
				<string>ssh</string>
			</array>
		</dict>
	</array>
	<key>NSServices</key>
	<array>
		<dict>
			<key>NSMenuItem</key>
			<dict>
				<key>default</key>
				<string>{SERVICE_TITLE}</string>
			</dict>
			<key>NSMessage</key>
			<string>openInTinc</string>
			<key>NSRequiredContext</key>
			<dict/>
			<key>NSSendFileTypes</key>
			<array>
				<string>public.folder</string>
				<string>public.shell-script</string>
				<string>public.unix-executable</string>
				<string>com.apple.terminal.shell-script</string>
			</array>
		</dict>
	</array>
	<key>CFBundleDevelopmentRegion</key>
	<string>zh_CN</string>
	<key>CFBundleLocalizations</key>
	<array>
		<string>en</string>
		<string>zh_CN</string>
	</array>
	<key>CFBundleDisplayName</key>
	<string>{APP_NAME}</string>
	<key>CFBundleExecutable</key>
	<string>tinc</string>
	<key>CFBundleIconFile</key>
	<string>{ICON_NAME}</string>
	<key>CFBundleIdentifier</key>
	<string>{BUNDLE_ID}</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>{APP_NAME}</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{version}</string>
	<key>CFBundleVersion</key>
	<string>{version}</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.developer-tools</string>
	<key>LSMinimumSystemVersion</key>
	<string>11.0</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSPrincipalClass</key>
	<string>NSApplication</string>
	<key>NSSupportsAutomaticGraphicsSwitching</key>
	<true/>
</dict>
</plist>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_plist_declares_open_in_tinc_service_and_is_valid_plist() {
        let plist = info_plist("1.2.3");
        let start = plist.find("<key>NSServices</key>").expect("声明了服务");
        let service = &plist[start..];
        let service = &service[..service.find("</array>\n\t<key>").unwrap()];
        for want in [
            "<string>Open in Tinc</string>",
            "<key>NSMessage</key>\n\t\t\t<string>openInTinc</string>",
            "<key>NSRequiredContext</key>\n\t\t\t<dict/>",
            "<string>public.folder</string>",
            "<string>public.shell-script</string>",
            "<string>public.unix-executable</string>",
            "<string>com.apple.terminal.shell-script</string>",
        ] {
            assert!(service.contains(want), "{want}\n{service}");
        }
        assert!(!service.contains("public.data") && !service.contains("public.item"));

        if cfg!(target_os = "macos") {
            let file =
                std::env::temp_dir().join(format!("tinc-info-{}.plist", std::process::id()));
            std::fs::write(&file, &plist).unwrap();
            let lint = Command::new("plutil")
                .arg("-lint")
                .arg(&file)
                .output()
                .unwrap();
            let _ = std::fs::remove_file(&file);
            assert!(
                lint.status.success(),
                "{}",
                String::from_utf8_lossy(&lint.stdout)
            );
        }
    }

    #[test]
    fn info_plist_declares_terminal_document_types() {
        let plist = info_plist("1.2.3");
        let start = plist.find("<key>CFBundleDocumentTypes</key>").unwrap();
        let types = &plist[start..];
        let types = &types[..types.find("\t</array>\n\t<key>").unwrap()];
        for kind in [
            "public.folder",
            "com.apple.terminal.shell-script",
            "public.shell-script",
            "public.unix-executable",
        ] {
            assert!(types.contains(&format!("<string>{kind}</string>")), "{kind}");
        }
        for ext in SHELL_EXTENSIONS {
            assert!(types.contains(&format!("\t<string>{ext}</string>")), "{ext}");
        }
        assert_eq!(types.matches("<string>Alternate</string>").count(), 3);
        assert_eq!(types.matches("<string>Shell</string>").count(), 3);
    }

    #[test]
    fn info_plist_declares_ssh_url_scheme() {
        let plist = info_plist("1.2.3");
        let start = plist
            .find("<key>CFBundleURLTypes</key>")
            .expect("声明了协议");
        let urls = &plist[start..];
        let urls = &urls[..urls.find("</array>\n\t<key>").unwrap()];
        assert!(urls.contains("<string>ssh</string>"), "{urls}");
        assert!(urls.contains(&format!("<string>{BUNDLE_ID}</string>")), "{urls}");
    }

    #[test]
    fn services_menu_titles_are_written_for_each_language() {
        let dir =
            std::env::temp_dir().join(format!("tinc-services-menu-{}", std::process::id()));
        write_services_menu(&dir).unwrap();
        let read = |language: &str| {
            std::fs::read_to_string(dir.join(format!("{language}.lproj/ServicesMenu.strings")))
                .unwrap()
        };
        assert_eq!(read("en"), "\"Open in Tinc\" = \"Open in Tinc\";\n");
        assert_eq!(read("zh-Hans"), "\"Open in Tinc\" = \"在 Tinc 中打开\";\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
