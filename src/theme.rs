use ratatui::style::Color;

/// WCAG contrast between two explicit sRGB colors. A terminal palette
/// cannot be measured from an ANSI index alone.
pub fn contrast(a: Color, b: Color) -> Option<f64> {
    fn luminance(color: Color) -> Option<f64> {
        let Color::Rgb(r, g, b) = color else {
            return None;
        };
        let channel = |x: u8| {
            let c = f64::from(x) / 255.;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        Some(0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b))
    }
    let (x, y) = (luminance(a)?, luminance(b)?);
    Some((x.max(y) + 0.05) / (x.min(y) + 0.05))
}

use ratatui::{buffer::Buffer, style::Modifier};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Styles are assigned by role before rendering and resolved in one pass
/// over the visible cells. This includes popups after Clear and child TUIs.
pub const ACCENT: Color = Color::Cyan;
pub const MUTED: Color = Color::DarkGray;
pub const EDGE: Color = Color::Gray;
pub const GOLD: Color = Color::Yellow;
pub const INK: Color = Color::Black;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    #[default]
    Auto,
    Dark,
    Light,
    High,
}

impl Theme {
    pub const CHOICES: [Self; 4] = [Self::Auto, Self::Dark, Self::Light, Self::High];

    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dark => "dark",
            Self::Light => "light",
            Self::High => "high-contrast",
        }
    }

    fn path() -> Option<PathBuf> {
        let root = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                env::var_os("HOME")
                    .map(|p| PathBuf::from(p).join(".config"))
                    .filter(|p| p.is_absolute())
            })?;
        Some(root.join("mpa/theme"))
    }

    fn read(path: &Path) -> Option<Self> {
        let s = fs::read_to_string(path).ok()?;
        Self::CHOICES.into_iter().find(|t| t.name() == s.trim())
    }

    pub fn load() -> Self {
        Self::path()
            .as_deref()
            .and_then(Self::read)
            .unwrap_or_default()
    }

    fn write(self, path: &Path) -> io::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("missing configuration directory"))?;
        fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        writeln!(tmp, "{}", self.name())?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        Ok(())
    }

    pub fn save(self) -> io::Result<()> {
        self.write(&Self::path().ok_or_else(|| io::Error::other("no home directory for theme"))?)
    }

    fn detect(self, background: Option<&str>, rgb: bool, plain: bool) -> Option<Self> {
        if self != Self::Auto {
            return Some(self);
        }
        if plain {
            return None;
        }
        if !rgb {
            return None;
        }
        match background.and_then(|s| s.split(';').next_back()?.parse::<u8>().ok()) {
            Some(7 | 15) => Some(Self::Light),
            Some(0..=6 | 8) => Some(Self::Dark),
            _ => None,
        }
    }

    pub fn paint(self, buffer: &mut Buffer) {
        let term = env::var("TERM").unwrap_or_default();
        let rgb = env::var("COLORTERM")
            .is_ok_and(|s| matches!(s.to_lowercase().as_str(), "truecolor" | "24bit"))
            || term.contains("direct")
            || term.contains("truecolor");
        let plain = term == "dumb" || env::var_os("NO_COLOR").is_some_and(|s| !s.is_empty());
        let resolved = self.detect(env::var("COLORFGBG").ok().as_deref(), rgb, plain);
        finish(buffer, resolved);
    }
}

struct Palette {
    page: Color,
    body: Color,
    muted: Color,
    edge: Color,
    focus: Color,
    warning: Color,
    error: Color,
    success: Color,
}

impl Palette {
    fn for_theme(theme: Theme) -> Self {
        use Color::Rgb as C;
        match theme {
            Theme::Light => Self {
                page: C(248, 250, 253),
                body: C(22, 31, 47),
                muted: C(78, 92, 113),
                edge: C(88, 103, 128),
                focus: C(0, 91, 88),
                warning: C(127, 67, 0),
                error: C(150, 25, 43),
                success: C(19, 92, 54),
            },
            Theme::High => Self {
                page: C(0, 0, 0),
                body: C(255, 255, 255),
                muted: C(218, 223, 236),
                edge: C(200, 205, 220),
                focus: C(100, 255, 241),
                warning: C(255, 233, 67),
                error: C(255, 157, 157),
                success: C(126, 255, 132),
            },
            Theme::Dark | Theme::Auto => Self {
                page: C(14, 21, 32),
                body: C(235, 241, 248),
                muted: C(159, 177, 200),
                edge: C(134, 154, 180),
                focus: C(85, 218, 201),
                warning: C(255, 201, 110),
                error: C(255, 144, 151),
                success: C(114, 223, 149),
            },
        }
    }
}

fn finish(buffer: &mut Buffer, theme: Option<Theme>) {
    let palette = theme.map(Palette::for_theme);
    for cell in &mut buffer.content {
        let selected = matches!(cell.bg, Color::Cyan | Color::Gray | Color::DarkGray);
        let strong = matches!(
            cell.fg,
            Color::Cyan | Color::LightRed | Color::Red | Color::Yellow
        );
        if selected {
            cell.modifier.insert(Modifier::BOLD);
        }
        if let Some(p) = &palette {
            if selected {
                cell.fg = p.page;
                cell.bg = p.focus;
            } else {
                cell.bg = p.page;
                cell.fg = match cell.fg {
                    MUTED => p.muted,
                    EDGE => p.edge,
                    ACCENT => p.focus,
                    GOLD => p.warning,
                    Color::LightRed | Color::Red => p.error,
                    Color::LightGreen | Color::Green => p.success,
                    _ => p.body,
                };
            }
        } else {
            // Use the terminal's own foreground/background as a pair. No
            // assumption about ANSI indices is required for focus or text.
            cell.bg = Color::Reset;
            cell.fg = Color::Reset;
            if selected {
                cell.modifier.insert(Modifier::REVERSED);
            }
            if strong {
                cell.modifier.insert(Modifier::BOLD);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn text_edges_and_selected_items_meet_srgb_thresholds() {
        for theme in [Theme::Dark, Theme::Light, Theme::High] {
            let p = Palette::for_theme(theme);
            for fg in [
                p.body, p.muted, p.focus, p.warning, p.error, p.success, p.edge,
            ] {
                let ratio = contrast(fg, p.page).unwrap();
                assert!(
                    ratio >= if theme == Theme::High { 7. } else { 4.5 },
                    "{theme:?} {fg:?} {ratio}"
                );
            }
            let mut b = Buffer::empty(Rect::new(0, 0, 2, 1));
            b[(0, 0)].bg = Color::DarkGray;
            finish(&mut b, Some(theme));
            assert!(contrast(b[(0, 0)].bg, b[(1, 0)].bg).unwrap() >= 3.);
            assert!(b[(0, 0)].modifier.contains(Modifier::BOLD));
        }
    }

    #[test]
    fn unknown_background_and_limited_color_keep_the_terminal_pair() {
        assert_eq!(
            Theme::Auto.detect(Some("15;0"), true, false),
            Some(Theme::Dark)
        );
        assert_eq!(
            Theme::Auto.detect(Some("0;15"), true, false),
            Some(Theme::Light)
        );
        assert_eq!(Theme::Auto.detect(None, true, false), None);
        assert_eq!(Theme::Auto.detect(Some("15;0"), false, false), None);
        assert_eq!(
            Theme::Light.detect(Some("15;0"), true, false),
            Some(Theme::Light)
        );
        assert_eq!(Theme::Auto.detect(Some("15;0"), true, true), None);
        let mut b = Buffer::empty(Rect::new(0, 0, 1, 1));
        b[(0, 0)].bg = Color::Cyan;
        finish(&mut b, None);
        let c = &b[(0, 0)];
        assert_eq!((c.fg, c.bg), (Color::Reset, Color::Reset));
        assert!(c.modifier.contains(Modifier::REVERSED | Modifier::BOLD));
    }

    #[test]
    fn explicit_theme_is_local_and_survives_restart() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("mpa/theme");
        assert_eq!(Theme::read(&path), None);
        for t in Theme::CHOICES {
            t.write(&path).unwrap();
            assert_eq!(Theme::read(&path), Some(t));
        }
    }
}
