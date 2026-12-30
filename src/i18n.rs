use std::{
    env,
    io::{self, IsTerminal},
};

fn chinese(locale: &str) -> bool {
    locale
        .split(['_', '-', '.', '@'])
        .next()
        .is_some_and(|language| language.eq_ignore_ascii_case("zh"))
}

use std::sync::atomic::{AtomicBool, Ordering};
static SERVICE: AtomicBool = AtomicBool::new(false);

pub fn service_mode() {
    SERVICE.store(true, Ordering::Relaxed);
}

pub fn zh() -> bool {
    if SERVICE.load(Ordering::Relaxed) {
        return false;
    }
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|key| env::var(key).ok())
        .find(|value| !value.is_empty())
        .is_some_and(|locale| chinese(&locale))
}

pub fn tr(zh_text: &'static str, en_text: &'static str) -> &'static str {
    if zh() { zh_text } else { en_text }
}

pub fn color() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && io::stderr().is_terminal()
        && env::var_os("NO_COLOR").is_none()
        && env::var("TERM").as_deref() != Ok("dumb")
}

#[cfg(test)]
mod tests {
    use super::chinese;

    #[test]
    fn recognizes_chinese_locale_formats() {
        for locale in ["zh", "zh_CN.UTF-8", "zh-Hans-CN", "zh_TW@variant"] {
            assert!(chinese(locale));
        }
        for locale in ["", "C", "en_US.UTF-8", "zho", "ja_JP.UTF-8"] {
            assert!(!chinese(locale));
        }
    }
}
