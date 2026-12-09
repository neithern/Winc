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

    for name in ["LICENSE", "NOTICE"] {
        std::fs::copy(root().join(name), contents.join("Resources").join(name)).map_err(io)?;
    }

    let picture = load_svg(ICON_SOURCE)?;
    let icon = contents.join("Resources").join(format!("{ICON_NAME}.icns"));
    write_icns(&bundle, ICON_NAME, &icon, |pixels| {
        macos_icon(&picture, pixels)
    })?;

    run(Command::new("codesign")
        .args(["--force", "--sign", "-"])
        .arg(&helper))?;
    run(Command::new("codesign")
        .args(["--force", "--sign", "-"])
        .arg(&app))?;
    run(Command::new("codesign")
        .args(["--verify", "--strict"])
        .arg(&app))?;

    Ok((app, version.to_owned()))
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

fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>zh_CN</string>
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
