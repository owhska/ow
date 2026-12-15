//! Syntax highlighting: syntect for the languages it bundles, a small
//! built-in tokenizer (see `langs.rs`) for the rest. Both are incremental:
//! per-line start states are cached and invalidated from the edited line.
use crate::langs::{self, Lang};
use ratatui::style::{Color, Modifier, Style};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};
use syntect::highlighting::{
    FontStyle, HighlightIterator, HighlightState, Highlighter as SyHl, Style as SyStyle, Theme,
    ThemeSet,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
static THEMES: OnceLock<ThemeSet> = OnceLock::new();
static ACTIVE_THEME: OnceLock<RwLock<String>> = OnceLock::new();

fn ss() -> &'static SyntaxSet {
    SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn themes() -> &'static ThemeSet {
    THEMES.get_or_init(|| {
        let mut ts = ThemeSet::load_defaults();
        ts.themes.retain(|name, _| {
            let lower = name.to_ascii_lowercase();
            !lower.contains("base16") && !lower.contains("solarized") && name != "InspiredGitHub"
        });
        ts.themes.insert(CUSTOM.to_string(), custom_theme());
        ts.themes
            .insert(VIM_DEFAULT_LIGHT.to_string(), vim_default_light_theme());
        ts.themes
            .insert(SOLAR.to_string(), solar_theme(SOLAR, (240, 226, 179)));
        ts.themes
            .insert(SKA.to_string(), solar_theme(SKA, (242, 223, 133)));
        ts.themes
            .insert(GITHUB_DARK.to_string(), github_dark_theme());
        ts.themes.insert(BASIC.to_string(), basic_theme());
        ts.themes.insert(REVERSE.to_string(), reverse_theme());
        ts.themes.insert(VIM_VIM.to_string(), vim_vim_theme());
        ts
    })
}

fn resolve_theme_name(name: &str, themes: &ThemeSet) -> Option<String> {
    let name = name.trim();
    let resolved = match name.to_ascii_lowercase().as_str() {
        "ow" => CUSTOM,
        "dark" | "github dark" | "inspiredgithub" | "inspired-github" => GITHUB_DARK,
        "vim-light" | "vim default light" => VIM_DEFAULT_LIGHT,
        "basic" => BASIC,
        "reverse" => REVERSE,
        "vim-vim" | "vim_vim" => VIM_VIM,
        _ => name,
    };
    themes
        .themes
        .contains_key(resolved)
        .then(|| resolved.to_string())
}

fn active_theme() -> &'static RwLock<String> {
    ACTIVE_THEME.get_or_init(|| {
        let theme_set = themes();
        let requested = std::env::var("OW_THEME")
            .ok()
            .or_else(|| std::fs::read_to_string(crate::editor::ow_config_dir().join("theme")).ok());
        let name = requested
            .as_deref()
            .and_then(|name| resolve_theme_name(name, theme_set))
            .unwrap_or_else(|| CUSTOM.to_string());
        RwLock::new(name)
    })
}

fn active_theme_name() -> String {
    active_theme().read().unwrap().clone()
}

fn theme() -> &'static Theme {
    let name = active_theme_name();
    themes()
        .themes
        .get(&name)
        .unwrap_or(&themes().themes[CUSTOM])
}

fn is_light() -> bool {
    active_theme_name().to_ascii_lowercase().contains("light")
}

fn truecolor() -> bool {
    static TC: OnceLock<bool> = OnceLock::new();
    *TC.get_or_init(|| {
        std::env::var("COLORTERM")
            .map(|v| v.contains("truecolor") || v.contains("24bit"))
            .unwrap_or(false)
    })
}

fn rgb(r: u8, g: u8, b: u8) -> Color {
    if truecolor() {
        return Color::Rgb(r, g, b);
    }
    let (ri, gi, bi) = (r as i32, g as i32, b as i32);
    if (ri - gi).abs() < 10 && (gi - bi).abs() < 10 {
        let avg = (ri + gi + bi) / 3;
        if avg < 4 {
            return Color::Indexed(16);
        }
        if avg > 247 {
            return Color::Indexed(231);
        }
        return Color::Indexed(232 + ((avg - 8).max(0) * 24 / 247).min(23) as u8);
    }
    let q = |v: i32| ((v * 5 + 127) / 255) as u8;
    Color::Indexed(16 + 36 * q(ri) + 6 * q(gi) + q(bi))
}

// ------------------------------------------------------- custom "ow" theme
/// The default colour scheme. Edit the values here to retheme the whole editor
/// (syntax, built-in tokenizer, git gutter, selection, current line).
pub mod palette {
    use ratatui::style::{Color, Modifier, Style};
    pub type Rgb = (u8, u8, u8);
    pub const FG: Rgb = (0xFF, 0xFF, 0xFF);
    pub const DIM: Rgb = (0x98, 0x98, 0x98);
    pub const KEYWORD: Rgb = (0xFE, 0xAC, 0xD0); // pink
    pub const FUNC: Rgb = (0x79, 0xA8, 0xFF); // blue
    pub const STRING: Rgb = (0x6A, 0xE4, 0xB9); // aqua green
    pub const TYPE: Rgb = (0x00, 0xD3, 0xD0); // cyan
    pub const CONST: Rgb = (0xD0, 0xBC, 0x00); // yellow
    pub const VARIABLE: Rgb = FG;
    pub const COMMENT: Rgb = DIM;
    pub const SPECIAL: Rgb = (0xB6, 0xA0, 0xFF); // lilac
    pub const ERROR: Rgb = (0xFF, 0x80, 0x59); // coral
    pub const WARN: Rgb = CONST;
    pub const INFO: Rgb = (0x44, 0xBC, 0x44); // green
    pub const SEL: Rgb = (0x2F, 0x44, 0x7F);
    pub const LINE: Rgb = (0x1A, 0x1A, 0x1A);

    /// Palette entry -> terminal colour (truecolor or nearest of 256).
    pub fn c(rgb: Rgb) -> Color {
        if super::is_github_dark_theme() {
            let rgb = match rgb {
                FG => (0xE6, 0xED, 0xF3),
                DIM => (0x8B, 0x94, 0x9E),
                KEYWORD | ERROR => (0xFF, 0x7B, 0x72),
                FUNC => (0xD2, 0xA8, 0xFF),
                STRING => (0xA5, 0xD6, 0xFF),
                TYPE => (0xF0, 0x88, 0x3E),
                CONST => (0x79, 0xC0, 0xFF),
                SPECIAL => (0x79, 0xC0, 0xFF),
                INFO => (0x3F, 0xB9, 0x50),
                SEL => (0x26, 0x4F, 0x78),
                LINE => (0x16, 0x1B, 0x22),
                _ => rgb,
            };
            return super::rgb(rgb.0, rgb.1, rgb.2);
        }
        if super::is_basic_theme() {
            return match rgb {
                FG => Color::Black,
                DIM => Color::DarkGray,
                KEYWORD => Color::Red,
                FUNC | TYPE | CONST | SPECIAL => Color::Black,
                STRING => Color::Black,
                INFO => Color::DarkGray,
                ERROR => Color::Red,
                SEL => super::rgb(0xD6, 0xC5, 0xA9),
                LINE => super::rgb(0xBF, 0xB7, 0xB1),
                _ => super::rgb(rgb.0, rgb.1, rgb.2),
            };
        }
        if super::is_reverse_theme() {
            let rgb = match rgb {
                FG => (255, 255, 255),
                DIM => (179, 179, 179),
                KEYWORD => (0, 255, 255),
                FUNC => (135, 206, 250),
                STRING => (255, 99, 71),
                TYPE => (152, 251, 152),
                CONST => (127, 255, 212),
                SPECIAL => (255, 0, 255),
                ERROR => (213, 78, 83),
                INFO => (0, 255, 0),
                SEL => (65, 105, 225),
                LINE => (16, 16, 16),
                _ => rgb,
            };
            return super::rgb(rgb.0, rgb.1, rgb.2);
        }
        if super::is_vim_vim_theme() {
            let rgb = match rgb {
                FG => (221, 221, 221),
                DIM => (133, 133, 133),
                KEYWORD => (175, 95, 0),
                FUNC | TYPE | CONST => (221, 221, 221),
                STRING | ERROR => (204, 4, 3),
                SPECIAL => (13, 205, 205),
                INFO => (25, 203, 0),
                SEL => (48, 48, 48),
                LINE => (24, 24, 24),
                _ => rgb,
            };
            return super::rgb(rgb.0, rgb.1, rgb.2);
        }
        let rgb = if super::is_solar_theme() {
            match rgb {
                FG => (0, 0, 0),
                DIM => (64, 64, 64),
                KEYWORD => (0, 0, 0),
                FUNC => (0, 0, 255),
                STRING => (255, 69, 0),
                TYPE => (0, 0, 0),
                CONST => (255, 165, 0),
                SPECIAL => (0, 128, 0),
                ERROR => (255, 0, 0),
                INFO => (0, 0, 255),
                SEL => (224, 224, 208),
                LINE if super::is_ska_theme() => (242, 223, 133),
                LINE => (240, 226, 179),
                _ => rgb,
            }
        } else if super::is_vim_default_light() {
            match rgb {
                FG => (255, 255, 255),
                DIM => (140, 140, 140),
                KEYWORD => (205, 170, 255),
                FUNC => (135, 180, 255),
                STRING => (120, 225, 145),
                TYPE => (100, 220, 220),
                CONST => (255, 185, 90),
                SPECIAL => (255, 150, 220),
                ERROR => (255, 110, 100),
                INFO => (100, 220, 120),
                SEL => (45, 60, 100),
                LINE => (20, 20, 20),
                _ => rgb,
            }
        } else {
            rgb
        };
        super::rgb(rgb.0, rgb.1, rgb.2)
    }

    pub fn status_line_style(active: bool) -> Style {
        if super::is_github_dark_theme() {
            if active {
                Style::default()
                    .fg(super::rgb(0xE6, 0xED, 0xF3))
                    .bg(super::rgb(0x30, 0x36, 0x3D))
            } else {
                Style::default()
                    .fg(super::rgb(0x8B, 0x94, 0x9E))
                    .bg(super::rgb(0x16, 0x1B, 0x22))
            }
        } else if super::is_basic_theme() {
            if active {
                Style::default()
                    .fg(super::rgb(0x1A, 0x1B, 0x18))
                    .bg(super::rgb(0xA7, 0x9F, 0x97))
            } else {
                Style::default()
                    .fg(super::rgb(0x1A, 0x1B, 0x18))
                    .bg(super::rgb(0x9B, 0x93, 0x8B))
            }
        } else if super::is_reverse_theme() {
            if active {
                Style::default()
                    .fg(super::rgb(0xBB, 0xBB, 0xBC))
                    .bg(super::rgb(0x33, 0x33, 0x33))
            } else {
                Style::default()
                    .fg(super::rgb(0xCC, 0xCC, 0xCC))
                    .bg(super::rgb(0x03, 0x02, 0x01))
            }
        } else if super::is_vim_vim_theme() {
            if active {
                Style::default()
                    .fg(super::rgb(0xDD, 0xDD, 0xDD))
                    .bg(super::rgb(0x30, 0x30, 0x30))
            } else {
                Style::default()
                    .fg(super::rgb(0x88, 0x88, 0x88))
                    .bg(super::rgb(0x18, 0x18, 0x18))
            }
        } else if super::is_solar_theme() {
            if active {
                Style::default()
                    .fg(Color::Black)
                    .bg(super::rgb(128, 255, 160))
            } else {
                Style::default()
                    .fg(super::rgb(64, 64, 64))
                    .bg(if super::is_ska_theme() {
                        super::rgb(242, 223, 133)
                    } else {
                        super::rgb(240, 226, 179)
                    })
            }
        } else if active {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default().bg(c(LINE)).fg(c(DIM))
        }
    }

    pub fn menu_selected_style() -> Style {
        if super::is_github_dark_theme() {
            Style::default()
                .fg(super::rgb(0xE6, 0xED, 0xF3))
                .bg(super::rgb(0x26, 0x4F, 0x78))
        } else if super::is_basic_theme() {
            Style::default()
                .fg(super::rgb(0x1A, 0x1B, 0x18))
                .bg(super::rgb(0xD8, 0xC7, 0xAD))
        } else if super::is_reverse_theme() {
            Style::default().fg(c(FG)).bg(super::rgb(0x48, 0x48, 0x48))
        } else if super::is_vim_vim_theme() {
            Style::default()
                .fg(super::rgb(0xFF, 0xFF, 0xFF))
                .bg(super::rgb(0x30, 0x30, 0x30))
                .add_modifier(Modifier::BOLD)
        } else if super::is_solar_theme() {
            Style::default()
                .fg(Color::Black)
                .bg(super::rgb(128, 255, 160))
        } else {
            Style::default().fg(c(FG)).bg(c(SEL))
        }
    }

    pub fn cursor_style() -> Style {
        if super::is_vim_vim_theme() {
            Style::default().add_modifier(Modifier::REVERSED)
        } else if super::is_github_dark_theme() {
            Style::default()
                .fg(Color::White)
                .bg(super::rgb(0x2F, 0x81, 0xF7))
        } else {
            Style::default()
                .fg(Color::Black)
                .bg(super::rgb(255, 165, 0))
        }
    }

    pub fn search_bg() -> Color {
        if super::is_github_dark_theme() {
            super::rgb(0x9E, 0x6A, 0x03)
        } else if super::is_basic_theme() {
            super::rgb(0xE5, 0xDA, 0xC8)
        } else if super::is_reverse_theme() {
            super::rgb(0xEE, 0x82, 0xEE)
        } else if super::is_vim_vim_theme() {
            super::rgb(0xFF, 0xFF, 0x00)
        } else if super::is_solar_theme() {
            super::rgb(128, 255, 160)
        } else if super::is_vim_default_light() {
            Color::Indexed(11)
        } else {
            c(WARN)
        }
    }

    pub fn search_fg() -> Color {
        if super::is_github_dark_theme() {
            super::rgb(0xE6, 0xED, 0xF3)
        } else if super::is_reverse_theme() {
            super::rgb(0x65, 0x43, 0x21)
        } else {
            Color::Black
        }
    }

    pub fn border_color() -> Color {
        if super::is_github_dark_theme() {
            super::rgb(0x30, 0x36, 0x3D)
        } else if super::is_reverse_theme() {
            super::rgb(0x40, 0x40, 0x40)
        } else if super::is_vim_vim_theme() {
            super::rgb(0x50, 0x50, 0x50)
        } else {
            c(DIM)
        }
    }

    pub fn cursor_line_number_style() -> Style {
        let color = if super::is_github_dark_theme() {
            super::rgb(0x79, 0xC0, 0xFF)
        } else if super::is_vim_vim_theme() {
            super::rgb(0xDD, 0xDD, 0xDD)
        } else {
            super::rgb(0xFF, 0xFF, 0x00)
        };
        Style::default().fg(color).add_modifier(Modifier::BOLD)
    }

    pub fn warn_color() -> Color {
        if super::is_github_dark_theme() {
            super::rgb(0xD2, 0x99, 0x22)
        } else if super::is_reverse_theme() {
            super::rgb(0xFF, 0x8C, 0x00)
        } else if super::is_vim_vim_theme() {
            super::rgb(0xAF, 0x5F, 0x00)
        } else {
            c(WARN)
        }
    }

    pub fn git_unstaged_color() -> Color {
        if super::is_basic_theme() {
            Color::Red
        } else if super::is_github_dark_theme() {
            super::rgb(0xD2, 0x99, 0x22)
        } else if super::is_solar_theme() {
            super::rgb(179, 107, 0)
        } else if super::is_vim_vim_theme() {
            super::rgb(0x0D, 0xCD, 0xCD)
        } else {
            warn_color()
        }
    }

    pub fn git_staged_color() -> Color {
        if super::is_basic_theme() {
            basic_git_green()
        } else if super::is_github_dark_theme() {
            super::rgb(0x3F, 0xB9, 0x50)
        } else if super::is_reverse_theme() {
            super::rgb(0x00, 0xFF, 0x00)
        } else if super::is_vim_vim_theme() {
            super::rgb(0x19, 0xCB, 0x00)
        } else {
            c(INFO)
        }
    }

    pub fn git_untracked_color() -> Color {
        if super::is_basic_theme() {
            Color::Red
        } else if super::is_github_dark_theme() {
            super::rgb(0xFF, 0x7B, 0x72)
        } else if super::is_reverse_theme() {
            super::rgb(0xD5, 0x4E, 0x53)
        } else if super::is_vim_vim_theme() {
            super::rgb(0xCC, 0x04, 0x03)
        } else {
            c(ERROR)
        }
    }

    pub fn git_diff_added_color() -> Option<Color> {
        if super::is_basic_theme() {
            Some(basic_git_green())
        } else if super::is_github_dark_theme() {
            Some(super::rgb(0x3F, 0xB9, 0x50))
        } else if super::is_reverse_theme() {
            Some(super::rgb(0x00, 0xFF, 0x00))
        } else if super::is_vim_vim_theme() {
            Some(super::rgb(0x19, 0xCB, 0x00))
        } else {
            None
        }
    }

    fn basic_git_green() -> Color {
        super::rgb(0, 100, 0)
    }

    pub fn git_diff_removed_color() -> Option<Color> {
        if super::is_basic_theme() {
            Some(Color::Red)
        } else if super::is_github_dark_theme() {
            Some(super::rgb(0xF8, 0x51, 0x49))
        } else if super::is_reverse_theme() {
            Some(super::rgb(0xFF, 0x40, 0x40))
        } else if super::is_vim_vim_theme() {
            Some(super::rgb(0xCC, 0x04, 0x03))
        } else {
            None
        }
    }

    pub fn git_diff_hunk_color() -> Option<Color> {
        if super::is_basic_theme() {
            Some(Color::DarkGray)
        } else if super::is_github_dark_theme() {
            Some(super::rgb(0x79, 0xC0, 0xFF))
        } else if super::is_reverse_theme() {
            Some(super::rgb(0x40, 0xBF, 0xFF))
        } else if super::is_vim_vim_theme() {
            Some(super::rgb(0x0D, 0xCD, 0xCD))
        } else {
            None
        }
    }

    pub fn git_diff_meta_color() -> Option<Color> {
        if super::is_basic_theme() {
            Some(Color::DarkGray)
        } else if super::is_github_dark_theme() {
            Some(super::rgb(0x8B, 0x94, 0x9E))
        } else if super::is_vim_vim_theme() {
            Some(super::rgb(0x50, 0x50, 0x50))
        } else {
            None
        }
    }

    pub fn git_commit_id_color() -> Color {
        if super::is_basic_theme() {
            Color::Red
        } else if super::is_github_dark_theme() {
            super::rgb(0x79, 0xC0, 0xFF)
        } else {
            warn_color()
        }
    }
}

const CUSTOM: &str = "ow";
const VIM_DEFAULT_LIGHT: &str = "vim-default-light";
const SOLAR: &str = "solar";
const SKA: &str = "ska";
const GITHUB_DARK: &str = "github-dark";
const BASIC: &str = "basic";
const REVERSE: &str = "reverse";
const VIM_VIM: &str = "vim-vim";

fn is_custom() -> bool {
    active_theme_name() == CUSTOM
}

fn is_vim_default_light() -> bool {
    active_theme_name() == VIM_DEFAULT_LIGHT
}

pub fn is_github_dark_theme() -> bool {
    active_theme_name() == GITHUB_DARK
}

pub fn is_solar_theme() -> bool {
    let name = active_theme_name();
    name == SOLAR || name == SKA
}

fn is_ska_theme() -> bool {
    active_theme_name() == SKA
}

pub fn is_basic_theme() -> bool {
    active_theme_name() == BASIC
}

pub fn is_reverse_theme() -> bool {
    active_theme_name() == REVERSE
}

pub fn is_vim_vim_theme() -> bool {
    active_theme_name() == VIM_VIM
}

pub fn terminal_theme_style() -> Option<Style> {
    if is_github_dark_theme() {
        Some(
            Style::default()
                .fg(rgb(0xE6, 0xED, 0xF3))
                .bg(rgb(0x0D, 0x11, 0x17)),
        )
    } else if is_basic_theme() {
        Some(
            Style::default()
                .fg(rgb(0x1A, 0x1B, 0x18))
                .bg(rgb(0xBF, 0xB7, 0xB1)),
        )
    } else if is_solar_theme() {
        Some(Style::default().fg(Color::Black).bg(if is_ska_theme() {
            rgb(242, 223, 133)
        } else {
            rgb(240, 226, 179)
        }))
    } else if is_vim_default_light() {
        Some(Style::default().fg(Color::White).bg(Color::Black))
    } else if is_light() {
        Some(Style::default().fg(Color::Black).bg(Color::White))
    } else {
        None
    }
}

pub fn theme_names() -> Vec<String> {
    let mut names: Vec<String> = themes().themes.keys().cloned().collect();
    names.sort();
    names
}

pub fn set_theme(name: &str) -> Result<String, String> {
    let theme_set = themes();
    let Some(name) = resolve_theme_name(name, theme_set) else {
        return Err(format!("Unknown theme: {name}"));
    };
    let file = crate::editor::ow_config_dir().join("theme");
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Could not save theme: {error}"))?;
    }
    std::fs::write(&file, &name).map_err(|error| format!("Could not save theme: {error}"))?;
    *active_theme().write().unwrap() = name.clone();
    Ok(name)
}

fn custom_theme() -> Theme {
    use palette::*;
    use syntect::highlighting::{
        Color as C, ScopeSelectors, StyleModifier, ThemeItem, ThemeSettings,
    };
    let col = |p: Rgb| C {
        r: p.0,
        g: p.1,
        b: p.2,
        a: 255,
    };
    let mut scopes: Vec<ThemeItem> = Vec::new();
    let mut add = |sel: &str, fg: Option<Rgb>, fs: Option<FontStyle>| {
        if let Ok(scope) = sel.parse::<ScopeSelectors>() {
            scopes.push(ThemeItem {
                scope,
                style: StyleModifier {
                    foreground: fg.map(col),
                    background: None,
                    font_style: fs,
                },
            });
        }
    };
    // Later / more specific selectors win.
    add(
        "comment, punctuation.definition.comment",
        Some(COMMENT),
        None,
    );
    add("string, punctuation.definition.string", Some(STRING), None);
    add(
        "constant, support.constant, variable.other.constant, constant.numeric, keyword.other.unit",
        Some(CONST),
        None,
    );
    add(
        "constant.character.escape, constant.other.placeholder, constant.other.placeholder punctuation",
        Some(SPECIAL),
        None,
    );
    add("keyword, storage, storage.modifier", Some(KEYWORD), None);
    add("keyword.operator, punctuation, meta.brace", Some(FG), None);
    add("punctuation.definition.string", Some(STRING), None);
    add("punctuation.definition.comment", Some(COMMENT), None);
    add(
        "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, entity.name.trait, entity.name.namespace, entity.name.union, entity.other.inherited-class, support.type, support.class, storage.type.primitive, storage.type.numeric, storage.type.core, storage.type.struct, storage.type.enum, storage.type.trait, storage.type.class",
        Some(TYPE),
        None,
    );
    add(
        "variable, support.variable, variable.parameter, variable.other",
        Some(VARIABLE),
        None,
    );
    add(
        "entity.name.function, support.function, variable.function, meta.function-call entity.name.function",
        Some(FUNC),
        None,
    );
    add(
        "variable.language, variable.parameter.function.language",
        Some(SPECIAL),
        None,
    );
    add(
        "support.macro, entity.name.function.macro, entity.name.function.preprocessor, meta.preprocessor, meta.annotation, meta.attribute, punctuation.definition.annotation, variable.annotation, storage.modifier.lifetime, entity.name.lifetime",
        Some(SPECIAL),
        None,
    );
    add("entity.name.tag", Some(KEYWORD), None);
    add("entity.other.attribute-name", Some(FUNC), None);
    add(
        "markup.heading, entity.name.section",
        Some(FUNC),
        Some(FontStyle::BOLD),
    );
    add("markup.bold", None, Some(FontStyle::BOLD));
    add(
        "markup.underline.link, string.other.link",
        Some(FUNC),
        Some(FontStyle::UNDERLINE),
    );
    add(
        "markup.raw, markup.inline.raw, markup.quote",
        Some(STRING),
        None,
    );
    add(
        "markup.inserted, meta.diff.header.to-file",
        Some(INFO),
        None,
    );
    add(
        "markup.deleted, meta.diff.header.from-file",
        Some(ERROR),
        None,
    );
    add("markup.changed", Some(WARN), None);
    add(
        "meta.diff.header, meta.diff.index, meta.separator.diff",
        Some(DIM),
        None,
    );
    add(
        "meta.diff.range, punctuation.definition.range.diff",
        Some(SPECIAL),
        None,
    );
    add("invalid.deprecated", Some(WARN), None);
    add("invalid, invalid.illegal", Some(ERROR), None);
    Theme {
        name: Some(CUSTOM.into()),
        author: None,
        settings: ThemeSettings {
            foreground: Some(col(FG)),
            selection: Some(col(SEL)),
            line_highlight: Some(col(LINE)),
            ..Default::default()
        },
        scopes,
    }
}

fn solar_theme(name: &str, background: (u8, u8, u8)) -> Theme {
    use syntect::highlighting::{
        Color as C, ScopeSelectors, StyleModifier, ThemeItem, ThemeSettings,
    };
    let col = |r, g, b| C { r, g, b, a: 255 };
    let mut scopes = Vec::new();
    let mut add = |selectors: &str, foreground, font_style| {
        if let Ok(scope) = selectors.parse::<ScopeSelectors>() {
            scopes.push(ThemeItem {
                scope,
                style: StyleModifier {
                    foreground: Some(foreground),
                    background: None,
                    font_style,
                },
            });
        }
    };
    let black = col(0, 0, 0);
    let orange_red = col(255, 69, 0);
    let blue = col(0, 0, 255);
    let green = col(0, 128, 0);
    let red = col(255, 0, 0);
    let orange = col(255, 165, 0);
    let gray = col(96, 96, 96);
    add("comment", gray, None);
    add("string, string.special", orange_red, None);
    add("entity.name.function", blue, Some(FontStyle::BOLD));
    add("support.function", blue, Some(FontStyle::BOLD));
    add(
        "keyword, storage, variable, constant, entity.name.type, support.type, entity.name.namespace, entity.other.attribute-name",
        black,
        Some(FontStyle::BOLD),
    );
    add("keyword.operator, punctuation", black, None);
    add("symbol", green, None);
    add("invalid, invalid.illegal", red, None);
    add("warning, markup.changed", orange, None);
    add("markup.inserted", col(0, 128, 0), None);
    add("markup.deleted", red, None);
    add(
        "markup.heading, entity.name.section, punctuation.definition.heading",
        blue,
        Some(FontStyle::BOLD),
    );
    add("markup.bold", black, Some(FontStyle::BOLD));
    add("markup.italic", gray, Some(FontStyle::ITALIC));
    add(
        "markup.underline.link, string.other.link, entity.name.link",
        blue,
        Some(FontStyle::UNDERLINE),
    );
    add("markup.raw, markup.inline.raw", col(0, 128, 0), None);
    add("markup.quote", gray, Some(FontStyle::ITALIC));
    add(
        "markup.list, punctuation.definition.list",
        green,
        Some(FontStyle::BOLD),
    );
    add("markup.strikethrough", gray, Some(FontStyle::ITALIC));
    Theme {
        name: Some(name.to_string()),
        author: Some("ow".to_string()),
        settings: ThemeSettings {
            foreground: Some(black),
            background: Some(col(background.0, background.1, background.2)),
            selection: Some(col(224, 224, 208)),
            line_highlight: Some(col(background.0, background.1, background.2)),
            ..Default::default()
        },
        scopes,
    }
}

fn github_dark_theme() -> Theme {
    use syntect::highlighting::{
        Color as C, ScopeSelectors, StyleModifier, ThemeItem, ThemeSettings,
    };
    let col = |r, g, b| C { r, g, b, a: 255 };
    let mut scopes = Vec::new();
    let mut add = |selectors: &str, foreground, font_style| {
        if let Ok(scope) = selectors.parse::<ScopeSelectors>() {
            scopes.push(ThemeItem {
                scope,
                style: StyleModifier {
                    foreground: Some(foreground),
                    background: None,
                    font_style,
                },
            });
        }
    };
    let foreground = col(230, 237, 243);
    add(
        "comment, punctuation.definition.comment",
        col(139, 148, 158),
        None,
    );
    add(
        "keyword, storage, storage.modifier",
        col(255, 123, 114),
        None,
    );
    add(
        "string, punctuation.definition.string",
        col(165, 214, 255),
        None,
    );
    add(
        "constant, constant.numeric, constant.language",
        col(121, 192, 255),
        None,
    );
    add(
        "entity.name.function, support.function, variable.function",
        col(210, 168, 255),
        None,
    );
    add(
        "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, entity.name.trait, entity.name.namespace, support.type, support.class, storage.type",
        col(240, 136, 62),
        None,
    );
    add(
        "variable, variable.parameter, variable.other",
        foreground,
        None,
    );
    add(
        "variable.language, support.constant",
        col(121, 192, 255),
        None,
    );
    add(
        "entity.name.tag, punctuation.definition.tag",
        col(127, 219, 202),
        None,
    );
    add("entity.other.attribute-name", col(121, 192, 255), None);
    add(
        "markup.heading, entity.name.section",
        col(121, 192, 255),
        Some(FontStyle::BOLD),
    );
    add("markup.bold", foreground, Some(FontStyle::BOLD));
    add("markup.italic", foreground, Some(FontStyle::ITALIC));
    add(
        "markup.underline.link, string.other.link, entity.name.link",
        col(121, 192, 255),
        Some(FontStyle::UNDERLINE),
    );
    add("markup.raw, markup.inline.raw", col(165, 214, 255), None);
    add("markup.inserted", col(63, 185, 80), None);
    add("markup.deleted", col(248, 81, 73), None);
    add("markup.changed", col(210, 153, 34), None);
    add(
        "invalid, invalid.illegal",
        col(255, 123, 114),
        Some(FontStyle::BOLD),
    );
    Theme {
        name: Some(GITHUB_DARK.to_string()),
        author: Some("GitHub".to_string()),
        settings: ThemeSettings {
            foreground: Some(foreground),
            background: Some(col(13, 17, 23)),
            selection: Some(col(38, 79, 120)),
            line_highlight: Some(col(22, 27, 34)),
            ..Default::default()
        },
        scopes,
    }
}

fn vim_default_light_theme() -> Theme {
    use syntect::highlighting::{
        Color as C, ScopeSelectors, StyleModifier, ThemeItem, ThemeSettings,
    };
    let col = |r, g, b| C { r, g, b, a: 255 };
    let mut scopes = Vec::new();
    let mut add = |selectors: &str, foreground| {
        if let Ok(scope) = selectors.parse::<ScopeSelectors>() {
            scopes.push(ThemeItem {
                scope,
                style: StyleModifier {
                    foreground: Some(foreground),
                    background: None,
                    font_style: None,
                },
            });
        }
    };
    add("comment", col(135, 95, 255));
    add("keyword, storage", col(0, 0, 160));
    add("string", col(0, 110, 0));
    add("constant.numeric, constant.character", col(150, 70, 0));
    add("entity.name.function, support.function", col(30, 70, 180));
    add("entity.name.type, support.type", col(0, 100, 110));
    add(
        "entity.name.tag, entity.other.attribute-name",
        col(130, 0, 120),
    );
    Theme {
        name: Some(VIM_DEFAULT_LIGHT.to_string()),
        author: Some("ow".to_string()),
        settings: ThemeSettings {
            foreground: Some(col(255, 255, 255)),
            background: Some(col(0, 0, 0)),
            selection: Some(col(45, 60, 100)),
            line_highlight: Some(col(20, 20, 20)),
            ..Default::default()
        },
        scopes,
    }
}

fn basic_theme() -> Theme {
    use syntect::highlighting::{
        Color as C, ScopeSelectors, StyleModifier, ThemeItem, ThemeSettings,
    };
    let col = |r, g, b| C { r, g, b, a: 255 };
    let mut scopes = Vec::new();
    let mut add = |selectors: &str, foreground, font_style| {
        if let Ok(scope) = selectors.parse::<ScopeSelectors>() {
            scopes.push(ThemeItem {
                scope,
                style: StyleModifier {
                    foreground: Some(foreground),
                    background: None,
                    font_style,
                },
            });
        }
    };
    let black = col(0, 0, 0);
    let red = col(170, 0, 0);
    let charcoal = col(0, 0, 0);
    add(
        "comment, punctuation.definition.comment",
        col(0x6B, 0x3B, 0xDB),
        None,
    );
    add(
        "string, punctuation.definition.string",
        charcoal,
        Some(FontStyle::BOLD),
    );
    add("keyword, storage", red, Some(FontStyle::BOLD));
    add(
        "entity.name.function, support.function, variable.function, entity.name.type, support.type, entity.name.class, storage.type",
        charcoal,
        Some(FontStyle::BOLD),
    );
    add("variable, variable.parameter", charcoal, None);
    add(
        "constant.language, constant.character.escape, constant.other.placeholder, variable.other.dollar",
        red,
        Some(FontStyle::BOLD),
    );
    add(
        "markup.inserted, meta.diff.header.to-file",
        col(0, 128, 0),
        None,
    );
    add("markup.deleted, meta.diff.header.from-file", red, None);
    add(
        "meta.diff.header, meta.diff.index, meta.separator.diff",
        col(96, 96, 96),
        None,
    );
    add(
        "meta.diff.range, punctuation.definition.range.diff",
        col(96, 96, 96),
        Some(FontStyle::BOLD),
    );
    Theme {
        name: Some(BASIC.to_string()),
        author: Some("ow".to_string()),
        settings: ThemeSettings {
            foreground: Some(black),
            background: Some(col(0xBF, 0xB7, 0xB1)),
            selection: Some(col(0xE2, 0xD3, 0xBC)),
            line_highlight: Some(col(0xC3, 0xBC, 0xB6)),
            ..Default::default()
        },
        scopes,
    }
}

fn reverse_theme() -> Theme {
    use syntect::highlighting::{
        Color as C, ScopeSelectors, StyleModifier, ThemeItem, ThemeSettings,
    };
    let col = |r, g, b| C { r, g, b, a: 255 };
    let mut scopes = Vec::new();
    let mut add = |selectors: &str, foreground| {
        if let Ok(scope) = selectors.parse::<ScopeSelectors>() {
            scopes.push(ThemeItem {
                scope,
                style: StyleModifier {
                    foreground: Some(foreground),
                    background: None,
                    font_style: None,
                },
            });
        }
    };
    let white = col(255, 255, 255);
    add("comment, punctuation.definition.comment", col(255, 127, 36));
    add("string, punctuation.definition.string", col(255, 99, 71));
    add(
        "constant, support.constant, variable.other.constant, constant.numeric, keyword.other.unit",
        col(127, 255, 212),
    );
    add("keyword, storage, storage.modifier", col(0, 255, 255));
    add("keyword.operator, punctuation, meta.brace", white);
    add(
        "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, entity.name.trait, entity.name.namespace, entity.name.union, entity.other.inherited-class, support.type, support.class, storage.type",
        col(152, 251, 152),
    );
    add(
        "variable, support.variable, variable.parameter, variable.other",
        col(238, 220, 130),
    );
    add(
        "entity.name.function, support.function, variable.function, meta.function-call entity.name.function",
        col(135, 206, 250),
    );
    add(
        "variable.language, variable.parameter.function.language, support.macro, entity.name.function.macro, entity.name.function.preprocessor, meta.preprocessor, meta.annotation, meta.attribute, punctuation.definition.annotation, variable.annotation, storage.modifier.lifetime, entity.name.lifetime",
        col(255, 0, 255),
    );
    add("entity.name.tag", col(0, 255, 255));
    add("entity.other.attribute-name", col(135, 206, 250));
    add("markup.inserted, meta.diff.header.to-file", col(0, 255, 0));
    add(
        "markup.deleted, meta.diff.header.from-file",
        col(255, 64, 64),
    );
    add("markup.changed", col(64, 191, 255));
    add(
        "meta.diff.header, meta.diff.index, meta.separator.diff",
        col(176, 176, 176),
    );
    add(
        "meta.diff.range, punctuation.definition.range.diff",
        col(255, 0, 255),
    );
    add("invalid, invalid.illegal", col(213, 78, 83));
    Theme {
        name: Some(REVERSE.to_string()),
        author: Some("ow".to_string()),
        settings: ThemeSettings {
            foreground: Some(white),
            selection: Some(col(65, 105, 225)),
            ..Default::default()
        },
        scopes,
    }
}

fn vim_vim_theme() -> Theme {
    use syntect::highlighting::{
        Color as C, ScopeSelectors, StyleModifier, ThemeItem, ThemeSettings,
    };
    let col = |r, g, b| C { r, g, b, a: 255 };
    let mut scopes = Vec::new();
    let mut add = |selectors: &str, foreground, font_style| {
        if let Ok(scope) = selectors.parse::<ScopeSelectors>() {
            scopes.push(ThemeItem {
                scope,
                style: StyleModifier {
                    foreground: Some(foreground),
                    background: None,
                    font_style,
                },
            });
        }
    };
    let fg = col(221, 221, 221);
    let red = col(204, 4, 3);
    let orange = col(175, 95, 0);
    let green = col(25, 203, 0);
    let cyan = col(13, 205, 205);
    let magenta = col(203, 30, 209);
    let purple = col(135, 95, 255);
    add("comment, punctuation.definition.comment", purple, None);
    add(
        "string, punctuation.definition.string, constant.character.escape",
        red,
        None,
    );
    add(
        "constant.language.boolean, constant.language.null, keyword.other.boolean",
        green,
        None,
    );
    add("keyword, storage, storage.modifier", orange, None);
    add("keyword.operator", green, None);
    add("punctuation, meta.brace", cyan, None);
    add("entity.name.function", fg, None);
    add(
        "meta.function-call entity.name.function, variable.function, entity.name.function.method",
        magenta,
        None,
    );
    add("support.function, support.function.builtin", green, None);
    add("variable, variable.parameter, variable.other", fg, None);
    add("variable.language", cyan, None);
    add(
        "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, entity.name.trait, entity.name.namespace, entity.name.union, entity.other.inherited-class, support.type, support.class, storage.type",
        fg,
        None,
    );
    add(
        "storage.type.primitive, storage.type.builtin, support.type.builtin",
        green,
        None,
    );
    add(
        "support.macro, entity.name.function.macro, entity.name.function.preprocessor, meta.preprocessor, meta.annotation, meta.attribute",
        magenta,
        None,
    );
    add("entity.name.tag, punctuation.definition.tag", cyan, None);
    add("entity.other.attribute-name", fg, None);
    add(
        "markup.heading, entity.name.section",
        cyan,
        Some(FontStyle::BOLD),
    );
    add("markup.bold", fg, Some(FontStyle::BOLD));
    add("markup.italic", fg, Some(FontStyle::ITALIC));
    add(
        "markup.underline.link, string.other.link, entity.name.link",
        cyan,
        Some(FontStyle::UNDERLINE),
    );
    add("markup.raw, markup.inline.raw", red, None);
    add("markup.inserted, meta.diff.header.to-file", green, None);
    add("markup.deleted, meta.diff.header.from-file", red, None);
    add("markup.changed", cyan, None);
    add("invalid, invalid.illegal", red, Some(FontStyle::BOLD));
    Theme {
        name: Some(VIM_VIM.to_string()),
        author: Some("ow".to_string()),
        settings: ThemeSettings {
            foreground: Some(fg),
            selection: Some(col(48, 48, 48)),
            ..Default::default()
        },
        scopes,
    }
}

// ---------------------------------------------------------------- palette
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tok {
    Normal,
    Bracket,
    Variable,
    Keyword,
    Type,
    Str,
    Escape,
    Comment,
    Number,
    Literal,
    Func,
    Attr,
    Section,
    Key,
}

fn basic_tok_style(t: Tok) -> Style {
    match t {
        Tok::Bracket => Style::default()
            .fg(Color::Black)
            .add_modifier(Modifier::BOLD),
        Tok::Normal | Tok::Variable | Tok::Key | Tok::Number | Tok::Attr => {
            Style::default().fg(Color::Black)
        }
        Tok::Keyword | Tok::Literal | Tok::Escape => {
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
        }
        Tok::Section | Tok::Type | Tok::Func | Tok::Str => Style::default()
            .fg(Color::Black)
            .add_modifier(Modifier::BOLD),
        Tok::Comment => Style::default().fg(rgb(0x6B, 0x3B, 0xDB)),
    }
}

fn tok_style(t: Tok) -> Style {
    if is_custom() {
        use palette::*;
        let f = |p: Rgb| Style::default().fg(c(p));
        return match t {
            Tok::Normal | Tok::Bracket => f(FG),
            Tok::Variable => f(VARIABLE),
            Tok::Keyword => f(KEYWORD),
            Tok::Type => f(TYPE),
            Tok::Str => f(STRING),
            Tok::Escape => f(STRING),
            Tok::Comment => f(COMMENT),
            Tok::Number => f(CONST),
            Tok::Literal => f(CONST),
            Tok::Func => f(FUNC),
            Tok::Attr => f(SPECIAL),
            Tok::Section => f(SPECIAL).add_modifier(Modifier::BOLD),
            Tok::Key => f(FUNC),
        };
    }
    if is_reverse_theme() {
        use palette::*;
        let f = |p: Rgb| Style::default().fg(c(p));
        return match t {
            Tok::Normal | Tok::Bracket => f(FG),
            Tok::Variable => Style::default().fg(rgb(238, 220, 130)),
            Tok::Keyword => f(KEYWORD),
            Tok::Type => f(TYPE),
            Tok::Str | Tok::Escape => f(STRING),
            Tok::Comment => Style::default().fg(rgb(255, 127, 36)),
            Tok::Number | Tok::Literal => f(CONST),
            Tok::Func => f(FUNC),
            Tok::Attr | Tok::Section => f(SPECIAL),
            Tok::Key => f(FUNC),
        };
    }
    if is_vim_vim_theme() {
        use palette::*;
        return match t {
            Tok::Normal | Tok::Bracket | Tok::Variable | Tok::Number | Tok::Key => {
                Style::default().fg(c(FG))
            }
            Tok::Keyword => Style::default().fg(c(KEYWORD)),
            Tok::Type => Style::default().fg(c(TYPE)),
            Tok::Str | Tok::Escape => Style::default().fg(c(STRING)),
            Tok::Comment => Style::default().fg(rgb(135, 95, 255)),
            Tok::Literal => Style::default().fg(c(INFO)),
            Tok::Func => Style::default().fg(rgb(203, 30, 209)),
            Tok::Attr | Tok::Section => Style::default().fg(c(SPECIAL)),
        };
    }
    if is_vim_default_light() {
        return match t {
            Tok::Normal | Tok::Bracket => Style::default().fg(Color::White),
            Tok::Variable => Style::default().fg(Color::White),
            Tok::Keyword => Style::default().fg(rgb(205, 170, 255)),
            Tok::Type => Style::default().fg(rgb(100, 220, 220)),
            Tok::Str => Style::default().fg(rgb(120, 225, 145)),
            Tok::Escape => Style::default().fg(rgb(120, 225, 145)),
            Tok::Comment => Style::default().fg(Color::Indexed(99)),
            Tok::Number => Style::default().fg(rgb(255, 185, 90)),
            Tok::Literal => Style::default().fg(rgb(255, 185, 90)),
            Tok::Func => Style::default().fg(rgb(135, 180, 255)),
            Tok::Attr => Style::default().fg(rgb(255, 150, 220)),
            Tok::Section => Style::default()
                .fg(rgb(255, 150, 220))
                .add_modifier(Modifier::BOLD),
            Tok::Key => Style::default().fg(rgb(135, 180, 255)),
        };
    }
    if is_github_dark_theme() {
        return match t {
            Tok::Normal | Tok::Bracket | Tok::Variable => Style::default().fg(rgb(230, 237, 243)),
            Tok::Keyword => Style::default().fg(rgb(255, 123, 114)),
            Tok::Type => Style::default().fg(rgb(240, 136, 62)),
            Tok::Str | Tok::Escape => Style::default().fg(rgb(165, 214, 255)),
            Tok::Comment => Style::default().fg(rgb(139, 148, 158)),
            Tok::Number | Tok::Literal | Tok::Key => Style::default().fg(rgb(121, 192, 255)),
            Tok::Func => Style::default().fg(rgb(210, 168, 255)),
            Tok::Attr | Tok::Section => Style::default().fg(rgb(121, 192, 255)),
        };
    }
    if is_solar_theme() {
        return match t {
            Tok::Normal | Tok::Bracket | Tok::Variable => Style::default().fg(Color::Black),
            Tok::Keyword
            | Tok::Type
            | Tok::Number
            | Tok::Literal
            | Tok::Attr
            | Tok::Section
            | Tok::Key => Style::default()
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD),
            Tok::Str | Tok::Escape => Style::default().fg(rgb(255, 69, 0)),
            Tok::Comment => Style::default().fg(rgb(96, 96, 96)),
            Tok::Func => Style::default()
                .fg(rgb(0, 0, 255))
                .add_modifier(Modifier::BOLD),
        };
    }
    if is_basic_theme() {
        return basic_tok_style(t);
    }
    let light = is_light();
    let c = |d: (u8, u8, u8), l: (u8, u8, u8)| {
        let (r, g, b) = if light { l } else { d };
        Style::default().fg(rgb(r, g, b))
    };
    match t {
        Tok::Normal | Tok::Bracket | Tok::Variable => Style::default(),
        Tok::Keyword => c((180, 142, 173), (136, 57, 150)),
        Tok::Type => c((235, 203, 139), (150, 100, 0)),
        Tok::Str | Tok::Escape => c((163, 190, 140), (40, 120, 40)),
        Tok::Comment => c((101, 115, 126), (110, 120, 130)),
        Tok::Number | Tok::Literal => c((208, 135, 112), (190, 70, 30)),
        Tok::Func => c((143, 161, 179), (30, 80, 170)),
        Tok::Attr => c((150, 181, 180), (0, 120, 130)),
        Tok::Section => c((235, 203, 139), (150, 100, 0)).add_modifier(Modifier::BOLD),
        Tok::Key => c((143, 161, 179), (30, 80, 170)),
    }
}

// ------------------------------------------------------- extra tokenizer
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum St {
    Normal,
    Block(u32),
    Multi(&'static str),
}

fn starts(ch: &[char], i: usize, s: &str) -> bool {
    let mut k = i;
    for c in s.chars() {
        if ch.get(k) != Some(&c) {
            return false;
        }
        k += 1;
    }
    true
}

fn fill(out: &mut [Tok], from: usize, to: usize, t: Tok) {
    let to = to.min(out.len());
    for x in out.iter_mut().take(to).skip(from) {
        *x = t;
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}
fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn interpolation_end(chars: &[char], start: usize) -> Option<usize> {
    if chars.get(start) != Some(&'$') {
        return None;
    }
    if chars.get(start + 1) == Some(&'{') {
        return chars[start + 2..]
            .iter()
            .position(|&c| c == '}')
            .map(|offset| start + offset + 3);
    }
    if !chars.get(start + 1).is_some_and(|&c| is_ident_start(c)) {
        return None;
    }
    let mut end = start + 2;
    while end < chars.len() && is_ident(chars[end]) {
        end += 1;
    }
    Some(end)
}

pub fn tokenize(lang: &Lang, line: &str, mut st: St) -> (Vec<Tok>, St) {
    let ch: Vec<char> = line.chars().collect();
    let n = ch.len();
    let mut out = vec![Tok::Normal; n];
    let mut i = 0;

    if st == St::Normal {
        let first = ch.iter().position(|c| !c.is_whitespace());
        if let Some(s) = first {
            if lang.section && ch[s] == '[' {
                let end = lang
                    .line_comments
                    .iter()
                    .filter_map(|lc| (s..n).find(|&k| starts(&ch, k, lc)))
                    .min()
                    .unwrap_or(n);
                fill(&mut out, s, end, Tok::Section);
                i = end;
            } else if lang.kv {
                if let Some(eq) = ch.iter().position(|&c| c == '=') {
                    let key_ok = ch[..eq]
                        .iter()
                        .all(|&c| c.is_alphanumeric() || " _.-\"'/".contains(c));
                    if key_ok && eq > s && !lang.line_comments.iter().any(|lc| starts(&ch, s, lc)) {
                        fill(&mut out, s, eq, Tok::Key);
                        i = eq + 1;
                    }
                }
            }
        }
    }

    while i < n {
        match st {
            St::Block(d) => {
                let (open, close) = lang.block.expect("block state without block comment");
                if lang.nested && starts(&ch, i, open) {
                    fill(&mut out, i, i + open.len(), Tok::Comment);
                    i += open.chars().count();
                    st = St::Block(d + 1);
                } else if starts(&ch, i, close) {
                    let l = close.chars().count();
                    fill(&mut out, i, i + l, Tok::Comment);
                    i += l;
                    st = if d <= 1 { St::Normal } else { St::Block(d - 1) };
                } else {
                    out[i] = Tok::Comment;
                    i += 1;
                }
            }
            St::Multi(delim) => {
                if ch[i] == '\\' && delim != "''" {
                    fill(&mut out, i, i + 2, Tok::Escape);
                    i += 2;
                } else if starts(&ch, i, delim) {
                    let l = delim.chars().count();
                    fill(&mut out, i, i + l, Tok::Str);
                    i += l;
                    st = St::Normal;
                } else if let Some(end) = interpolation_end(&ch, i) {
                    fill(&mut out, i, end, Tok::Escape);
                    i = end;
                } else {
                    out[i] = Tok::Str;
                    i += 1;
                }
            }
            St::Normal => {
                let c = ch[i];
                if let Some((open, _)) = lang.block {
                    if starts(&ch, i, open) {
                        let l = open.chars().count();
                        fill(&mut out, i, i + l, Tok::Comment);
                        i += l;
                        st = St::Block(1);
                        continue;
                    }
                }
                if lang.line_comments.iter().any(|lc| starts(&ch, i, lc)) {
                    fill(&mut out, i, n, Tok::Comment);
                    break;
                }
                if let Some(d) = lang.multi.iter().find(|d| starts(&ch, i, d)) {
                    let l = d.chars().count();
                    fill(&mut out, i, i + l, Tok::Str);
                    i += l;
                    st = St::Multi(d);
                    continue;
                }
                if lang.quotes.contains(c) {
                    let mut j = i + 1;
                    let mut escapes = Vec::new();
                    while j < n && ch[j] != c {
                        if ch[j] == '\\' {
                            let end = (j + 2).min(n);
                            escapes.push((j, end));
                            j = end;
                        } else if c != '\'' {
                            if let Some(end) = interpolation_end(&ch, j) {
                                escapes.push((j, end));
                                j = end;
                            } else {
                                j += 1;
                            }
                        } else {
                            j += 1;
                        }
                    }
                    let end = (j + 1).min(n);
                    fill(&mut out, i, end, Tok::Str);
                    for (escape_start, escape_end) in escapes {
                        fill(&mut out, escape_start, escape_end, Tok::Escape);
                    }
                    i = end;
                    continue;
                }
                if matches!(c, '(' | ')' | '{' | '}' | '[' | ']') {
                    out[i] = Tok::Bracket;
                    i += 1;
                    continue;
                }
                if lang.attrs && c == '@' && ch.get(i + 1).is_some_and(|&x| is_ident_start(x)) {
                    let mut j = i + 1;
                    while j < n && (is_ident(ch[j]) || ch[j] == '.') {
                        j += 1;
                    }
                    fill(&mut out, i, j, Tok::Attr);
                    i = j;
                    continue;
                }
                let prev_ident = i > 0 && is_ident(ch[i - 1]);
                if c.is_ascii_digit() && !prev_ident {
                    let mut j = i + 1;
                    while j < n
                        && (ch[j].is_alphanumeric()
                            || ch[j] == '_'
                            || (ch[j] == '.' && ch.get(j + 1).is_some_and(|x| x.is_ascii_digit())))
                    {
                        j += 1;
                    }
                    fill(&mut out, i, j, Tok::Number);
                    i = j;
                    continue;
                }
                if is_ident_start(c) {
                    let mut j = i + 1;
                    while j < n && is_ident(ch[j]) {
                        j += 1;
                    }
                    let word: String = ch[i..j].iter().collect();
                    let literal = matches!(
                        word.as_str(),
                        "true"
                            | "false"
                            | "True"
                            | "False"
                            | "null"
                            | "nil"
                            | "None"
                            | "undefined"
                            | "nullptr"
                    );
                    let w = if lang.ci { word.to_lowercase() } else { word };
                    let tok = if literal {
                        Tok::Literal
                    } else if lang.keywords.contains(&w.as_str()) {
                        Tok::Keyword
                    } else if lang.types.contains(&w.as_str()) {
                        Tok::Type
                    } else if ch[j..].iter().find(|c| !c.is_whitespace()) == Some(&'(') {
                        Tok::Func
                    } else if lang.cap_types
                        && ch[i].is_uppercase()
                        && w.chars().any(|c| c.is_lowercase())
                    {
                        Tok::Type
                    } else {
                        Tok::Variable
                    };
                    fill(&mut out, i, j, tok);
                    i = j;
                    continue;
                }
                i += 1;
            }
        }
    }
    (out, st)
}

// ------------------------------------------------------------ public API
type SyPair = (ParseState, HighlightState);

enum Engine {
    Plain,
    Syntect {
        syntax: &'static SyntaxReference,
        hl: SyHl<'static>,
        states: Vec<SyPair>,
        base: usize,
    },
    Extra {
        lang: &'static Lang,
        states: Vec<St>,
        base: usize,
    },
}

pub struct Highlighter {
    engine: Engine,
    pub name: String,
    comment: Option<&'static str>,
    style_cache: HashMap<usize, Arc<[Style]>>,
    style_cache_order: VecDeque<usize>,
    cached_style_chars: usize,
}

const MAX_LINE: usize = 4000;
const MAX_LINES: usize = 300_000;
const MAX_CACHED_STYLE_LINES: usize = 2048;
const MAX_CACHED_STYLE_CHARS: usize = 65_536;
/// Lines parsed sequentially before we give up and restart near the target.
const JUMP_LIMIT: usize = 1500;
const RESTART_CONTEXT: usize = 200;

impl Highlighter {
    pub fn plain() -> Self {
        Highlighter {
            engine: Engine::Plain,
            name: "Text".into(),
            comment: None,
            style_cache: HashMap::new(),
            style_cache_order: VecDeque::new(),
            cached_style_chars: 0,
        }
    }

    fn from_syntect(syntax: &'static SyntaxReference) -> Self {
        let hl = SyHl::new(theme());
        let st = init_state(syntax, &hl);
        Highlighter {
            comment: syntect_comment(&syntax.name),
            name: syntax.name.clone(),
            engine: Engine::Syntect {
                syntax,
                hl,
                states: vec![st],
                base: 0,
            },
            style_cache: HashMap::new(),
            style_cache_order: VecDeque::new(),
            cached_style_chars: 0,
        }
    }

    fn from_extra(lang: &'static Lang) -> Self {
        Highlighter {
            name: lang.name.to_string(),
            comment: lang.line_comments.first().copied(),
            engine: Engine::Extra {
                lang,
                states: vec![St::Normal],
                base: 0,
            },
            style_cache: HashMap::new(),
            style_cache_order: VecDeque::new(),
            cached_style_chars: 0,
        }
    }

    pub fn by_name(name: &str) -> Option<Self> {
        if let Some(l) = langs::by_name(name) {
            return Some(Self::from_extra(l));
        }
        ss().find_syntax_by_name(name)
            .or_else(|| ss().find_syntax_by_extension(name))
            .map(Self::from_syntect)
    }

    pub fn refresh_theme(&mut self) {
        if let Engine::Syntect {
            syntax,
            hl,
            states,
            base,
        } = &mut self.engine
        {
            *hl = SyHl::new(theme());
            *states = vec![init_state(*syntax, hl)];
            *base = 0;
        }
        self.invalidate(0);
    }

    pub fn list_names() -> Vec<String> {
        let mut v: Vec<String> = langs::LANGS.iter().map(|l| l.name.to_string()).collect();
        v.extend(
            ss().syntaxes()
                .iter()
                .filter(|s| !s.hidden)
                .map(|s| s.name.clone()),
        );
        v.sort();
        v.dedup();
        v
    }

    pub fn detect(path: Option<&Path>, first_line: &str) -> Self {
        let fname = path.and_then(|p| p.file_name()).and_then(|s| s.to_str());
        let ext = path
            .and_then(|p| p.extension())
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase());
        if let Some(l) = langs::find(ext.as_deref(), fname) {
            return Self::from_extra(l);
        }
        let alias = match ext.as_deref() {
            Some("jsx" | "mjs" | "cjs" | "es6") => Some("js"),
            Some("jsonc" | "json5" | "geojson" | "webmanifest") => Some("json"),
            Some("vue" | "svelte" | "htm" | "xhtml") => Some("html"),
            Some("zsh" | "ksh" | "fish") => Some("sh"),
            Some("hpp" | "hh" | "hxx" | "cc" | "cxx" | "ino") => Some("cpp"),
            Some("pyw" | "pyi" | "bzl") => Some("py"),
            Some("mdx" | "markdown") => Some("md"),
            Some("kt") => None,
            other => other,
        };
        let s = ss();
        let found = alias
            .and_then(|e| s.find_syntax_by_extension(e))
            .or_else(|| fname.and_then(|f| s.find_syntax_by_extension(f)))
            .or_else(|| s.find_syntax_by_first_line(first_line));
        match found {
            Some(syn) if syn.name != "Plain Text" => Self::from_syntect(syn),
            _ => Self::plain(),
        }
    }

    /// Line-comment token used by `comment-dwim`.
    pub fn comment_token(&self) -> Option<&'static str> {
        self.comment
    }

    pub fn invalidate(&mut self, from_line: usize) {
        self.style_cache.retain(|line, _| *line < from_line);
        self.style_cache_order.retain(|line| *line < from_line);
        self.cached_style_chars = self.style_cache.values().map(|styles| styles.len()).sum();

        match &mut self.engine {
            Engine::Plain => {}
            Engine::Syntect {
                syntax,
                hl,
                states,
                base,
            } => {
                if from_line < *base {
                    *base = 0;
                    *states = vec![init_state(syntax, hl)];
                } else {
                    states.truncate(from_line - *base + 1);
                }
            }
            Engine::Extra { states, base, .. } => {
                if from_line < *base {
                    *base = 0;
                    *states = vec![St::Normal];
                } else {
                    states.truncate(from_line - *base + 1);
                }
            }
        }
    }

    /// Per-character styles for `lines[idx]`, or None for plain text.
    ///
    /// Start-of-line states are cached. When the requested line is far past the
    /// cached region (e.g. jumping to the end of a huge file) parsing restarts
    /// a short distance before it instead of from line 0, trading perfect
    /// accuracy for responsiveness.
    pub fn line_styles(&mut self, lines: &[String], idx: usize) -> Option<Arc<[Style]>> {
        self.line_styles_with(lines.len(), idx, |line| lines.get(line).cloned())
    }

    pub fn line_styles_with(
        &mut self,
        line_count: usize,
        idx: usize,
        get_line: impl FnMut(usize) -> Option<String>,
    ) -> Option<Arc<[Style]>> {
        self.line_styles_inner(line_count, idx, None, get_line)
    }

    pub fn line_styles_for_line(
        &mut self,
        line_count: usize,
        idx: usize,
        line: &str,
        get_line: impl FnMut(usize) -> Option<String>,
    ) -> Option<Arc<[Style]>> {
        self.line_styles_inner(line_count, idx, Some(line), get_line)
    }

    fn line_styles_inner(
        &mut self,
        line_count: usize,
        idx: usize,
        current_line: Option<&str>,
        mut get_line: impl FnMut(usize) -> Option<String>,
    ) -> Option<Arc<[Style]>> {
        if matches!(&self.engine, Engine::Plain) || line_count > MAX_LINES {
            return None;
        }
        if let Some(styles) = self.style_cache.get(&idx) {
            return Some(Arc::clone(styles));
        }
        let owned_line = if current_line.is_none() {
            Some(get_line(idx)?)
        } else {
            None
        };
        let line = current_line.or(owned_line.as_deref())?;
        if line.len() > MAX_LINE {
            return None;
        }

        let mut styles = match &mut self.engine {
            Engine::Plain => return None,
            Engine::Syntect {
                syntax,
                hl,
                states,
                base,
            } => {
                if states.is_empty() || idx < *base {
                    *base = 0;
                    *states = vec![init_state(syntax, hl)];
                }
                if idx - *base >= states.len() && idx - (*base + states.len() - 1) > JUMP_LIMIT {
                    *base = idx.saturating_sub(RESTART_CONTEXT);
                    *states = vec![init_state(syntax, hl)];
                }
                while *base + states.len() <= idx {
                    let k = states.len() - 1;
                    let mut st = states[k].clone();
                    let context = get_line(*base + k)?;
                    run_syntect(&mut st, hl, &context);
                    states.push(st);
                }
                let mut st = states[idx - *base].clone();
                run_syntect(&mut st, hl, &line)
            }
            Engine::Extra { lang, states, base } => {
                if states.is_empty() || idx < *base {
                    *base = 0;
                    *states = vec![St::Normal];
                }
                if idx - *base >= states.len() && idx - (*base + states.len() - 1) > JUMP_LIMIT {
                    *base = idx.saturating_sub(RESTART_CONTEXT);
                    *states = vec![St::Normal];
                }
                while *base + states.len() <= idx {
                    let k = states.len() - 1;
                    let context = get_line(*base + k)?;
                    let (_, ns) = tokenize(lang, &context, states[k]);
                    states.push(ns);
                }
                let (toks, _) = tokenize(lang, &line, states[idx - *base]);
                toks.into_iter().map(tok_style).collect()
            }
        };

        if is_basic_theme() {
            bold_basic_brackets(&line, &mut styles);
        }

        if styles.len() <= MAX_CACHED_STYLE_CHARS {
            while self.style_cache.len() >= MAX_CACHED_STYLE_LINES
                || self.cached_style_chars + styles.len() > MAX_CACHED_STYLE_CHARS
            {
                let Some(expired) = self.style_cache_order.pop_front() else {
                    break;
                };
                if let Some(expired_styles) = self.style_cache.remove(&expired) {
                    self.cached_style_chars -= expired_styles.len();
                }
            }
            self.cached_style_chars += styles.len();
            let styles: Arc<[Style]> = styles.into();
            self.style_cache.insert(idx, Arc::clone(&styles));
            self.style_cache_order.push_back(idx);
            Some(styles)
        } else {
            Some(styles.into())
        }
    }
}

fn init_state(syntax: &'static SyntaxReference, hl: &SyHl<'static>) -> SyPair {
    (
        ParseState::new(syntax),
        HighlightState::new(hl, ScopeStack::new()),
    )
}

fn conv(s: SyStyle) -> Style {
    let fg = theme().settings.foreground;
    let mut st = Style::default();
    if Some(s.foreground) != fg || is_custom() {
        st = st.fg(rgb(s.foreground.r, s.foreground.g, s.foreground.b));
    }
    if s.font_style.contains(FontStyle::BOLD) {
        st = st.add_modifier(Modifier::BOLD);
    }
    if (is_solar_theme() || is_vim_vim_theme()) && s.font_style.contains(FontStyle::ITALIC) {
        st = st.add_modifier(Modifier::ITALIC);
    }
    if s.font_style.contains(FontStyle::UNDERLINE) {
        st = st.add_modifier(Modifier::UNDERLINED);
    }
    st
}

fn run_syntect(st: &mut SyPair, hl: &SyHl<'static>, line: &str) -> Vec<Style> {
    let l = format!("{line}\n");
    let ops = match st.0.parse_line(&l, ss()) {
        Ok(o) => o,
        Err(_) => return vec![Style::default(); line.chars().count()],
    };
    let mut out = Vec::with_capacity(line.len());
    for (style, text) in HighlightIterator::new(&mut st.1, &ops, &l, hl) {
        let s = conv(style);
        for c in text.chars() {
            if c != '\n' {
                out.push(s);
            }
        }
    }
    out
}

fn bold_basic_brackets(line: &str, styles: &mut [Style]) {
    let comment = Some(rgb(0x6B, 0x3B, 0xDB));
    for (style, character) in styles.iter_mut().zip(line.chars()) {
        if matches!(character, '(' | ')' | '{' | '}' | '[' | ']') && style.fg != comment {
            *style = style.add_modifier(Modifier::BOLD);
        }
    }
}

fn syntect_comment(name: &str) -> Option<&'static str> {
    Some(match name {
        "Rust" | "C" | "C++" | "Go" | "Java" | "JavaScript" | "C#" | "Objective-C"
        | "Objective-C++" | "PHP" | "Scala" | "Groovy" | "D" | "CSS" | "JSON" | "ActionScript"
        | "Pascal" => "//",
        "Python"
        | "Ruby"
        | "Ruby on Rails"
        | "Perl"
        | "YAML"
        | "Makefile"
        | "R"
        | "Tcl"
        | "Shell-Unix-Generic"
        | "Bourne Again Shell (bash)"
        | "Diff"
        | "Plain Text"
        | "Graphviz (DOT)" => "#",
        "Haskell" | "Lua" | "SQL" => "--",
        "LaTeX" | "TeX" | "Erlang" | "MATLAB" | "BibTeX" => "%",
        "Lisp" | "Clojure" => ";",
        "Batch File" => "REM ",
        "AppleScript" => "--",
        "OCaml" => return None,
        n if n.contains("Shell") => "#",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vim_default_light_theme_has_black_background_and_blue_comments() {
        let theme = &themes().themes[VIM_DEFAULT_LIGHT];
        assert_eq!(
            theme.settings.foreground,
            Some(syntect::highlighting::Color {
                r: 255,
                g: 255,
                b: 255,
                a: 255
            })
        );
        assert_eq!(
            theme.settings.background,
            Some(syntect::highlighting::Color {
                r: 0,
                g: 0,
                b: 0,
                a: 255
            })
        );
        assert!(theme.scopes.iter().any(|item| {
            item.style.foreground
                == Some(syntect::highlighting::Color {
                    r: 135,
                    g: 95,
                    b: 255,
                    a: 255,
                })
        }));
    }

    #[test]
    fn reverse_theme_uses_requested_colors_and_is_selectable() {
        let theme = &themes().themes[REVERSE];
        assert_eq!(theme.settings.background, None);
        assert_eq!(
            theme.settings.selection,
            Some(syntect::highlighting::Color {
                r: 65,
                g: 105,
                b: 225,
                a: 255
            })
        );
        assert_eq!(theme.settings.line_highlight, None);
        assert_eq!(
            resolve_theme_name("Reverse", themes()).as_deref(),
            Some(REVERSE)
        );
        for color in [
            (0, 255, 255),
            (135, 206, 250),
            (255, 99, 71),
            (152, 251, 152),
            (127, 255, 212),
            (238, 220, 130),
            (255, 127, 36),
        ] {
            assert!(theme.scopes.iter().any(|item| {
                item.style.foreground
                    == Some(syntect::highlighting::Color {
                        r: color.0,
                        g: color.1,
                        b: color.2,
                        a: 255,
                    })
            }));
        }
    }

    #[test]
    fn vim_vim_theme_uses_dark_vim_palette_and_is_selectable() {
        let theme = &themes().themes[VIM_VIM];
        assert_eq!(theme.settings.background, None);
        assert_eq!(
            theme.settings.selection,
            Some(syntect::highlighting::Color {
                r: 48,
                g: 48,
                b: 48,
                a: 255
            })
        );
        assert_eq!(theme.settings.line_highlight, None);
        assert_eq!(
            resolve_theme_name("vim_vim", themes()).as_deref(),
            Some(VIM_VIM)
        );
        for color in [
            (135, 95, 255),
            (204, 4, 3),
            (175, 95, 0),
            (25, 203, 0),
            (13, 205, 205),
            (203, 30, 209),
        ] {
            assert!(theme.scopes.iter().any(|item| {
                item.style.foreground
                    == Some(syntect::highlighting::Color {
                        r: color.0,
                        g: color.1,
                        b: color.2,
                        a: 255,
                    })
            }));
        }
    }

    #[test]
    fn reverse_and_vim_vim_keep_their_ui_and_git_palettes() {
        let previous = active_theme_name();

        *active_theme().write().unwrap() = REVERSE.to_string();
        assert_eq!(palette::search_bg(), super::rgb(0xEE, 0x82, 0xEE));
        assert_eq!(palette::search_fg(), super::rgb(0x65, 0x43, 0x21));
        assert_eq!(palette::border_color(), super::rgb(0x40, 0x40, 0x40));
        assert_eq!(
            palette::status_line_style(true).bg,
            Some(super::rgb(0x33, 0x33, 0x33))
        );
        assert_eq!(
            palette::menu_selected_style().bg,
            Some(super::rgb(0x48, 0x48, 0x48))
        );
        assert_eq!(palette::git_staged_color(), super::rgb(0x00, 0xFF, 0x00));
        assert_eq!(
            palette::git_diff_added_color(),
            Some(super::rgb(0x00, 0xFF, 0x00))
        );
        assert_eq!(
            palette::git_diff_removed_color(),
            Some(super::rgb(0xFF, 0x40, 0x40))
        );
        assert_eq!(
            palette::git_diff_hunk_color(),
            Some(super::rgb(0x40, 0xBF, 0xFF))
        );

        *active_theme().write().unwrap() = VIM_VIM.to_string();
        assert_eq!(palette::search_bg(), super::rgb(0xFF, 0xFF, 0x00));
        assert_eq!(palette::search_fg(), Color::Black);
        assert_eq!(palette::border_color(), super::rgb(0x50, 0x50, 0x50));
        assert_eq!(
            palette::status_line_style(true).bg,
            Some(super::rgb(0x30, 0x30, 0x30))
        );
        assert_eq!(
            palette::menu_selected_style().bg,
            Some(super::rgb(0x30, 0x30, 0x30))
        );
        assert!(
            palette::cursor_style()
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        assert_eq!(palette::git_staged_color(), super::rgb(0x19, 0xCB, 0x00));
        assert_eq!(palette::git_unstaged_color(), super::rgb(0x0D, 0xCD, 0xCD));
        assert_eq!(
            palette::git_diff_added_color(),
            Some(super::rgb(0x19, 0xCB, 0x00))
        );
        assert_eq!(
            palette::git_diff_removed_color(),
            Some(super::rgb(0xCC, 0x04, 0x03))
        );
        assert_eq!(
            palette::git_diff_hunk_color(),
            Some(super::rgb(0x0D, 0xCD, 0xCD))
        );

        *active_theme().write().unwrap() = previous;
    }

    #[test]
    fn basic_theme_uses_palette_background_and_restrained_colors() {
        let theme = &themes().themes[BASIC];
        assert_eq!(
            theme.settings.background,
            Some(syntect::highlighting::Color {
                r: 0xBF,
                g: 0xB7,
                b: 0xB1,
                a: 255
            })
        );
        assert_eq!(
            resolve_theme_name("Basic", themes()).as_deref(),
            Some(BASIC)
        );
        assert_eq!(resolve_theme_name("greige", themes()), None);
        for color in [
            (0x00, 0x00, 0x00),
            (0xAA, 0x00, 0x00),
            (0x6B, 0x3B, 0xDB),
            (0x00, 0x80, 0x00),
        ] {
            assert!(theme.scopes.iter().any(|item| {
                item.style.foreground
                    == Some(syntect::highlighting::Color {
                        r: color.0,
                        g: color.1,
                        b: color.2,
                        a: 255,
                    })
            }));
        }
        for color in [(0x00, 0xAA, 0xAA), (0xAA, 0x00, 0xAA)] {
            assert!(!theme.scopes.iter().any(|item| {
                item.style.foreground
                    == Some(syntect::highlighting::Color {
                        r: color.0,
                        g: color.1,
                        b: color.2,
                        a: 255,
                    })
            }));
        }
        assert!(theme.scopes.iter().any(|item| {
            item.style.foreground
                == Some(syntect::highlighting::Color {
                    r: 170,
                    g: 0,
                    b: 0,
                    a: 255,
                })
                && item.style.font_style == Some(FontStyle::BOLD)
        }));
    }

    #[test]
    fn basic_syntect_highlighting_bolds_only_code_brackets() {
        let syntax = ss().find_syntax_by_extension("rs").unwrap();
        let highlighter = SyHl::new(&themes().themes[BASIC]);
        let mut state = init_state(syntax, &highlighter);
        let line = r#"fn f() { let values = [1]; } let text = "[]"; // () {}"#;
        let mut styles = run_syntect(&mut state, &highlighter, line);
        bold_basic_brackets(line, &mut styles);

        for (index, character) in line.chars().enumerate() {
            if matches!(character, '(' | ')' | '{' | '}' | '[' | ']') {
                let should_be_bold = index < line.find("//").unwrap();
                assert_eq!(
                    styles[index].add_modifier.contains(Modifier::BOLD),
                    should_be_bold,
                    "unexpected bracket style at {index}: {character}"
                );
            }
        }
    }

    #[test]
    fn basic_builtin_highlighting_uses_red_and_selective_bold() {
        let keyword = basic_tok_style(Tok::Keyword);
        assert_eq!(keyword.fg, Some(Color::Red));
        assert!(keyword.add_modifier.contains(Modifier::BOLD));

        let literal = basic_tok_style(Tok::Literal);
        assert_eq!(literal.fg, Some(Color::Red));
        assert!(literal.add_modifier.contains(Modifier::BOLD));

        let function = basic_tok_style(Tok::Func);
        assert_eq!(function.fg, Some(Color::Black));
        assert!(function.add_modifier.contains(Modifier::BOLD));

        let bracket = basic_tok_style(Tok::Bracket);
        assert_eq!(bracket.fg, Some(Color::Black));
        assert!(bracket.add_modifier.contains(Modifier::BOLD));

        let variable = basic_tok_style(Tok::Variable);
        assert_eq!(variable.fg, Some(Color::Black));
        assert!(!variable.add_modifier.contains(Modifier::BOLD));

        assert_eq!(
            basic_tok_style(Tok::Comment).fg,
            Some(rgb(0x6B, 0x3B, 0xDB))
        );
    }

    #[test]
    fn github_dark_is_the_only_github_theme_and_replaces_legacy_aliases() {
        let theme_set = themes();
        let names = theme_names();
        assert!(names.contains(&GITHUB_DARK.to_string()));
        assert!(names.contains(&SOLAR.to_string()));
        assert!(!names.iter().any(|name| {
            let lower = name.to_ascii_lowercase();
            lower.contains("base16") || lower.contains("solarized") || name == "InspiredGitHub"
        }));
        assert_eq!(
            resolve_theme_name("dark", theme_set).as_deref(),
            Some(GITHUB_DARK)
        );
        assert_eq!(
            resolve_theme_name("InspiredGitHub", theme_set).as_deref(),
            Some(GITHUB_DARK)
        );
        assert_eq!(
            resolve_theme_name("inspired-github", theme_set).as_deref(),
            Some(GITHUB_DARK)
        );

        let theme = &theme_set.themes[GITHUB_DARK];
        assert_eq!(
            theme.settings.foreground,
            Some(syntect::highlighting::Color {
                r: 230,
                g: 237,
                b: 243,
                a: 255
            })
        );
        assert_eq!(
            theme.settings.background,
            Some(syntect::highlighting::Color {
                r: 13,
                g: 17,
                b: 23,
                a: 255
            })
        );
    }

    #[test]
    fn ska_theme_reuses_solar_palette_with_its_own_background() {
        let theme_set = themes();
        let names = theme_names();
        assert!(names.contains(&SKA.to_string()));
        assert_eq!(resolve_theme_name("ska", theme_set).as_deref(), Some(SKA));

        let solar = &theme_set.themes[SOLAR];
        let ska = &theme_set.themes[SKA];
        let expected_background = syntect::highlighting::Color {
            r: 242,
            g: 223,
            b: 133,
            a: 255,
        };
        assert_eq!(ska.settings.background, Some(expected_background));
        assert_eq!(ska.settings.line_highlight, Some(expected_background));
        assert_eq!(ska.scopes.len(), solar.scopes.len());
        assert_eq!(ska.settings.foreground, solar.settings.foreground);
        assert_eq!(ska.settings.selection, solar.settings.selection);
    }

    #[test]
    fn github_dark_highlights_markdown_constructs() {
        let syntax = ss().find_syntax_by_extension("md").unwrap();
        let theme = &themes().themes[GITHUB_DARK];
        let highlighter = SyHl::new(theme);
        let line = "# Heading\n";
        let mut state = init_state(syntax, &highlighter);
        let ops = state.0.parse_line(line, ss()).unwrap();
        let spans = HighlightIterator::new(&mut state.1, &ops, line, &highlighter)
            .map(|(style, text)| (text.to_string(), style))
            .collect::<Vec<_>>();
        let heading = spans
            .iter()
            .find(|(span, _)| span.contains("Heading"))
            .unwrap()
            .1;
        assert_eq!(
            heading.foreground,
            syntect::highlighting::Color {
                r: 121,
                g: 192,
                b: 255,
                a: 255
            }
        );
        assert!(heading.font_style.contains(FontStyle::BOLD));
    }

    #[test]
    fn typescript_tokens() {
        let l = langs::by_name("TypeScript").unwrap();
        let (t, _) = tokenize(l, "const x: number = 42; // hi", St::Normal);
        assert_eq!(t[0], Tok::Keyword);
        assert_eq!(t[6], Tok::Variable);
        assert_eq!(t[9], Tok::Type);
        assert_eq!(t[18], Tok::Number);
        assert_eq!(*t.last().unwrap(), Tok::Comment);
    }

    #[test]
    fn built_in_tokenizer_marks_boolean_and_null_literals() {
        let l = langs::by_name("TypeScript").unwrap();
        let line = "const enabled = true; const disabled = false; let absent = null;";
        let (tokens, _) = tokenize(l, line, St::Normal);
        let literals: String = line
            .chars()
            .zip(tokens)
            .filter_map(|(character, token)| (token == Tok::Literal).then_some(character))
            .collect();
        assert_eq!(literals, "truefalsenull");
    }

    #[test]
    fn built_in_tokenizer_separates_string_escapes_and_interpolations() {
        let l = langs::by_name("TypeScript").unwrap();
        let line = r#"const message = "ok\n $a ${foo}";"#;
        let (tokens, _) = tokenize(l, line, St::Normal);
        let highlighted: String = line
            .chars()
            .zip(tokens)
            .filter_map(|(character, token)| (token == Tok::Escape).then_some(character))
            .collect();
        assert_eq!(highlighted, r"\n$a${foo}");
    }

    #[test]
    fn built_in_tokenizer_marks_brackets_only_in_code() {
        let l = langs::by_name("TypeScript").unwrap();
        let line = r#"function f() { const values = [1]; } const text = "[]"; // () {}"#;
        let (tokens, _) = tokenize(l, line, St::Normal);
        let collect = |token| {
            line.chars()
                .zip(&tokens)
                .filter_map(|(character, found)| {
                    (matches!(character, '(' | ')' | '{' | '}' | '[' | ']') && *found == token)
                        .then_some(character)
                })
                .collect::<String>()
        };
        assert_eq!(collect(Tok::Bracket), "(){[]}");
        assert_eq!(collect(Tok::Str), "[]");
        assert_eq!(collect(Tok::Comment), "(){}");
    }

    #[test]
    fn multiline_state() {
        let l = langs::by_name("Kotlin").unwrap();
        let (_, st) = tokenize(l, "val s = \"\"\"abc", St::Normal);
        assert!(matches!(st, St::Multi(_)));
        let (t, st) = tokenize(l, "def\"\"\" + 1", st);
        assert_eq!(t[0], Tok::Str);
        assert_eq!(st, St::Normal);
        let (_, st) = tokenize(l, "/* a /* b", St::Normal);
        assert_eq!(st, St::Block(2));
    }

    #[test]
    fn toml_sections() {
        let l = langs::by_name("TOML").unwrap();
        let (t, _) = tokenize(l, "[package]", St::Normal);
        assert!(t.iter().all(|x| *x == Tok::Section));
        let (t, _) = tokenize(l, "name = \"x\"", St::Normal);
        assert_eq!(t[0], Tok::Key);
        assert_eq!(t[8], Tok::Str);
    }

    #[test]
    fn detect_languages() {
        for (f, want) in [
            ("a.rs", "Rust"),
            ("a.py", "Python"),
            ("a.ts", "TypeScript"),
            ("a.toml", "TOML"),
            ("Dockerfile", "Dockerfile"),
            ("Makefile", "Makefile"),
            ("a.go", "Go"),
            ("a.kt", "Kotlin"),
            ("a.jsx", "JavaScript"),
            ("a.md", "Markdown"),
        ] {
            let h = Highlighter::detect(Some(Path::new(f)), "");
            assert_eq!(h.name, want, "{f}");
        }
    }

    #[test]
    fn syntect_styles_len() {
        let mut h = Highlighter::detect(Some(Path::new("a.rs")), "");
        let lines = vec!["fn main() {".to_string(), "    let x = 1;".to_string()];
        let s = h.line_styles(&lines, 1).unwrap();
        assert_eq!(s.len(), lines[1].chars().count());
    }

    #[test]
    fn line_styles_are_cached_and_invalidated_after_edits() {
        let mut h = Highlighter::detect(Some(Path::new("a.rs")), "");
        let mut lines = vec!["fn main() {}".to_string()];

        let first = h.line_styles(&lines, 0).unwrap();
        let cached = h.line_styles(&lines, 0).unwrap();
        assert!(Arc::ptr_eq(&first, &cached));

        lines[0] = "// comment".to_string();
        h.invalidate(0);
        let updated = h.line_styles(&lines, 0).unwrap();
        assert!(!Arc::ptr_eq(&first, &updated));
        assert_ne!(first[0], updated[0]);
    }

    #[test]
    fn line_styles_reuse_the_line_already_loaded_for_rendering() {
        let mut highlighter = Highlighter::detect(Some(Path::new("a.rs")), "");
        let line = "fn main() {}";
        let styles = highlighter
            .line_styles_for_line(1, 0, line, |_| {
                panic!("current line should not be loaded again")
            })
            .unwrap();
        assert_eq!(styles.len(), line.chars().count());
    }

    #[test]
    fn style_cache_is_bounded() {
        let mut h = Highlighter::detect(Some(Path::new("a.ts")), "");
        let lines = (0..MAX_CACHED_STYLE_LINES + 1)
            .map(|line| format!("const value{line} = {line};"))
            .collect::<Vec<_>>();

        for line in 0..lines.len() {
            h.line_styles(&lines, line).unwrap();
        }

        assert_eq!(h.style_cache.len(), MAX_CACHED_STYLE_LINES);
        assert!(h.cached_style_chars <= MAX_CACHED_STYLE_CHARS);
    }

    #[test]
    fn extra_language_jumps_restart_near_the_target() {
        let mut h = Highlighter::detect(Some(Path::new("a.ts")), "");
        let lines = vec!["const value = 1;".to_string(); 20_000];

        h.line_styles(&lines, 19_999).unwrap();

        let Engine::Extra { base, states, .. } = &h.engine else {
            panic!("TypeScript should use the built-in tokenizer");
        };
        assert_eq!(*base, 19_999 - RESTART_CONTEXT);
        assert_eq!(states.len(), RESTART_CONTEXT + 1);
    }

    #[test]
    fn italic_styles_are_disabled_for_comments_and_themes() {
        assert!(
            !tok_style(Tok::Comment)
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        let themed = conv(SyStyle {
            font_style: FontStyle::ITALIC,
            ..SyStyle::default()
        });
        assert!(!themed.add_modifier.contains(Modifier::ITALIC));
    }
}
