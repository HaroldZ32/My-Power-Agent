//! Only a normal exit from the interactive console updates the preference.
use agent_channel::cli_common::{preference_dir, write_preference};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{env, fs, path::Path};

pub(super) static CHINESE: AtomicBool = AtomicBool::new(false);

fn chinese(locale: &str) -> bool {
    locale
        .split(['_', '-', '.', '@'])
        .next()
        .is_some_and(|v| v.eq_ignore_ascii_case("zh"))
}

fn read(path: &Path) -> Option<bool> {
    // A damaged setting (including a pipe or oversized file) must never
    // prevent the CLI from starting.
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 16 {
        return None;
    }
    match fs::read_to_string(path).ok()?.trim() {
        "zh" => Some(true),
        "en" => Some(false),
        _ => None,
    }
}

fn locale(key: &str) -> Option<bool> {
    let value = env::var(key).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| chinese(value))
}

pub(super) fn save() {
    if let Some(dir) = preference_dir() {
        // The terminal is already restored. An unwritable user directory
        // must not turn a successful quit into an error.
        let _ = write_preference(&dir.join("language"), tr("en", "zh"));
    }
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
        locale("MPA_LANG")
            .or_else(|| read(&preference_dir()?.join("language")))
            .or_else(|| {
                ["LC_ALL", "LC_MESSAGES", "LANG"]
                    .into_iter()
                    .find_map(locale)
            })
            .unwrap_or(false)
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

#[test]
fn only_complete_language_preferences_are_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mpa/language");
    assert_eq!(read(&path), None);
    for (value, expected) in [
        ("zh", Some(true)),
        ("en", Some(false)),
        ("zhx", None),
        ("", None),
    ] {
        write_preference(&path, value).unwrap();
        assert_eq!(read(&path), expected);
    }
    fs::write(&path, [0xff]).unwrap();
    assert_eq!(read(&path), None);
    fs::write(&path, "en\n".repeat(4096)).unwrap();
    assert_eq!(read(&path), None);
    assert_eq!(read(dir.path()), None);
}
