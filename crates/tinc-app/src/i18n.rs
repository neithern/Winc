//! Tinc 专属中英双语界面文案辅助（复用 `winc_i18n` 全局语言状态）。

use winc_i18n::{Locale, LocaleChoice};

/// 当前界面语言是否为英文。
#[inline]
pub(crate) fn is_en() -> bool {
    winc_i18n::locale() == Locale::EnUs
}

/// 按当前界面语言返回中文或英文静态文案。
#[inline]
pub(crate) fn tr(zh: &'static str, en: &'static str) -> &'static str {
    if is_en() { en } else { zh }
}

/// 应用配置中的界面语言选择（`None` 视为跟随系统）。
pub(crate) fn apply_choice(choice: Option<LocaleChoice>) -> Locale {
    let locale = choice.unwrap_or_default().resolve();
    winc_i18n::set_locale(locale);
    locale
}

/// 初始化 CLI 子命令使用的语言：
/// 1. 显式设置 `LC_ALL` / `LC_MESSAGES` 时优先遵循环境变量；
/// 2. 否则若 `config.json` 中固定了界面语言，遵循 Tinc 设置；
/// 3. 否则在「跟随系统」模式下：若在 Tinc 终端内且 `LANG` 为 Tinc 兜底注入的
///    `C.UTF-8` / `en_US.UTF-8`，回退到系统语言 `Locale::system()`；其余按 `Locale::terminal()`。
pub(crate) fn init_cli_locale() -> Locale {
    let explicit_lc = ["LC_ALL", "LC_MESSAGES"]
        .iter()
        .any(|k| std::env::var(k).ok().is_some_and(|v| !v.is_empty()));
    let locale = if explicit_lc {
        Locale::terminal()
    } else {
        let configured = crate::paths::config_path()
            .and_then(|path| winc_config::Config::reload_from(&path).map(|(c, _)| c))
            .and_then(|c| c.language);
        match configured {
            Some(LocaleChoice::Fixed(loc)) => loc,
            _ => {
                let in_tinc = std::env::var("TERM_PROGRAM").ok().as_deref() == Some("tinc");
                let lang = std::env::var("LANG").ok();
                if matches!(lang.as_deref(), Some("C.UTF-8" | "C.utf8"))
                    || (in_tinc && matches!(lang.as_deref(), Some("en_US.UTF-8")))
                {
                    Locale::system()
                } else {
                    Locale::terminal()
                }
            }
        }
    };
    winc_i18n::set_locale(locale);
    locale
}
