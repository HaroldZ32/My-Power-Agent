//! Display language for this CLI invocation. The menu can switch it at runtime.
use std::env;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) static CHINESE: AtomicBool = AtomicBool::new(false);

fn chinese(locale: &str) -> bool {
    locale
        .split(['_', '-', '.', '@'])
        .next()
        .is_some_and(|v| v.eq_ignore_ascii_case("zh"))
}

pub(super) fn init(args: &mut Vec<String>) -> super::Result<()> {
    let zh = if args.first().is_some_and(|a| a == "--lang") {
        let choice = match args.get(1).map(String::as_str) {
            Some("zh") => true,
            Some("en") => false,
            _ => return Err("Usage / 用法  mpa --lang en|zh [command]".into()),
        };
        args.drain(..2);
        choice
    } else {
        ["MPA_LANG", "LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(|key| env::var(key).ok())
            .find(|v| !v.trim().is_empty())
            .is_some_and(|v| chinese(v.trim()))
    };
    CHINESE.store(zh, Ordering::Relaxed);
    Ok(())
}

pub(super) fn toggle() {
    CHINESE.fetch_xor(true, Ordering::Relaxed);
}

pub(super) fn tr<'a>(en: &'a str, zh: &'a str) -> &'a str {
    if CHINESE.load(Ordering::Relaxed) {
        zh
    } else {
        en
    }
}

// Keep both format strings checked by the compiler, including named captures.
macro_rules! msg {
    ($en:literal, $zh:literal $(, $arg:expr)* $(,)?) => {
        if $crate::language::CHINESE.load(std::sync::atomic::Ordering::Relaxed) {
            format!($zh $(, $arg)*)
        } else {
            format!($en $(, $arg)*)
        }
    };
}
pub(super) use msg;

#[test]
fn locale_names() {
    for locale in ["zh", "zh_CN.UTF-8", "zh-Hant", "ZH_TW"] {
        assert!(chinese(locale));
    }
    for locale in ["en_US", "C.UTF-8", "fr", "zhang", ""] {
        assert!(!chinese(locale));
    }
}
