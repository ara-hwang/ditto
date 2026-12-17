use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow, ensure};
use roxmltree::Document;

macro_rules! palette {
    ($($field:ident: $key:literal = $default:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct Palette {
            $(pub $field: u32,)+
            pub caption_size: i32,
            pub caption_font_size: i32,
        }

        impl Default for Palette {
            fn default() -> Self {
                Self {
                    $($field: $default,)+
                    caption_size: 25,
                    caption_font_size: 19,
                }
            }
        }

        impl Palette {
            fn parse(xml: &str) -> Result<Self> {
                let doc = Document::parse(xml)?;
                let root = doc.root_element();
                ensure!(root.tag_name().name() == "Ditto_Theme_File", "Missing Ditto_Theme_File root");
                let value = |key| {
                    root.children()
                        .find(|node| node.has_tag_name(key))?
                        .first_child()?
                        .text()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                };
                let defaults = Self::default();
                Ok(Self {
                    $($field: value($key).and_then(color).unwrap_or(defaults.$field),)+
                    caption_size: value("CaptionSize").map(decimal).unwrap_or(defaults.caption_size),
                    caption_font_size: value("CaptionFontSize").map(decimal).unwrap_or(defaults.caption_font_size),
                })
            }
        }
    };
}

palette! {
    caption_left: "CaptionLeft" = 0xffffff,
    caption_right: "CaptionRight" = 0xcccccc,
    caption_left_topmost: "CaptionLeftTopMost" = 0xffffff,
    caption_right_topmost: "CaptionRightTopMost" = 0xcccccc,
    caption_left_disconnected: "CaptionLeftNotConnected" = 0xffffff,
    caption_right_disconnected: "CaptionRightNotConnected" = 0xffff00,
    caption_text: "CaptionTextColor" = 0xbfbfbf,
    border: "Border" = 0xcccccc,
    border_topmost: "BorderTopMost" = 0xcccccc,
    border_disconnected: "BorderNotConnected" = 0xcccccc,
    odd_bg: "ListBoxOddRowsBG" = 0xffffff,
    even_bg: "ListBoxEvenRowsBG" = 0xf3f3f3,
    odd_text: "ListBoxOddRowsText" = 0,
    even_text: "ListBoxEvenRowsText" = 0,
    selected_bg: "ListBoxSelectedBG" = 0xcccccc,
    selected_text: "ListBoxSelectedText" = 0,
    inactive_selected_bg: "ListBoxSelectedNoFocusBG" = 0xcccccc,
    inactive_selected_text: "ListBoxSelectedNoFocusText" = 0,
    pasted: "ClipPastedColor" = 0x00ff00,
    main_bg: "MainWindowBG" = 0xf0f0f0,
    search_bg: "SearchTextBoxFocusBG" = 0xffffff,
    search_text: "SearchTextBoxFocusText" = 0,
    search_border: "SearchTextBoxFocusBorder" = 0xffffff,
    search_highlight: "SearchTextHighlight" = 0xff0000,
    group_bg: "GroupTreeBG" = 0xf0f0f0,
    group_text: "GroupTreeText" = 0x7f7f7f,
    description_bg: "DescriptionWindowBG" = 0xf0f0f0,
    description_text: "DescriptionWindowText" = 0,
    scrollbar_thumb: "ScrollBarThumb" = 0xb4b4b4,
    scrollbar_hover: "ScrollBarThumbHover" = 0x8c8c8c,
    scrollbar_track: "ScrollBarTrack" = 0xf0f0f0,
}

pub const QUICK_PASTE_INDEX: u32 = 0xb4b4b4;

impl Palette {
    pub fn row(self, index: usize, selected: bool, active: bool) -> (u32, u32) {
        match (selected, active, index % 2) {
            (true, true, _) => (self.selected_bg, self.selected_text),
            (true, false, _) => (self.inactive_selected_bg, self.inactive_selected_text),
            (false, _, 0) => (self.odd_bg, self.odd_text),
            _ => (self.even_bg, self.even_text),
        }
    }
}

fn decimal(text: &str) -> i32 {
    let text = text.trim_start();
    let sign = usize::from(text.starts_with(['+', '-']));
    let digits = text[sign..].bytes().take_while(u8::is_ascii_digit).count();
    text[..sign + digits].parse().unwrap_or_default()
}

fn packed_colorref(value: i32) -> u32 {
    (value as u32).swap_bytes() >> 8
}

fn rgb(red: u8, green: u8, blue: u8) -> u32 {
    u32::from_be_bytes([0, red, green, blue])
}

fn color(text: &str) -> Option<u32> {
    if let Some(body) = text.get(4..text.len().saturating_sub(1)) {
        if text[..4].eq_ignore_ascii_case("rgb(") {
            let mut components = body.split([',', ' ']).filter(|part| !part.is_empty());
            let red = decimal(components.next()?);
            return match (components.next(), components.next()) {
                (None, None) => Some(packed_colorref(red)),
                (Some(green), Some(blue)) => {
                    Some(rgb(red as u8, decimal(green) as u8, decimal(blue) as u8))
                }
                _ => None,
            };
        }
        if text[..4].eq_ignore_ascii_case("hsl(") {
            let mut components = body.split([',', ' ', '%']).filter(|part| !part.is_empty());
            let mut next = || -> Option<f32> {
                let value = components.next()?.trim().parse::<f32>().ok()?;
                value.is_finite().then_some(value)
            };
            let hue = next()? / 360.;
            let saturation = next()?.clamp(0., 100.) / 100.;
            let lightness = next()?.clamp(0., 100.) / 100.;
            return Some(hsl(hue, saturation, lightness));
        }
    }
    if let Some(hex) = text.strip_prefix('#').filter(|hex| hex.len() == 6) {
        return u32::from_str_radix(hex, 16).ok();
    }
    Some(packed_colorref(decimal(text)))
}

fn hsl(hue: f32, saturation: f32, lightness: f32) -> u32 {
    let q = if lightness < 0.5 {
        lightness * (1. + saturation)
    } else {
        lightness + saturation - lightness * saturation
    };
    let p = 2. * lightness - q;
    let channel = |mut t: f32| {
        if t < 0. {
            t += 1.;
        } else if t > 1. {
            t -= 1.;
        }
        let value = if t < 1. / 6. {
            p + (q - p) * 6. * t
        } else if t < 0.5 {
            q
        } else if t < 2. / 3. {
            p + (q - p) * (2. / 3. - t) * 6.
        } else {
            p
        };
        (value * 255.).round() as u8
    };
    rgb(channel(hue + 1. / 3.), channel(hue), channel(hue - 1. / 3.))
}

macro_rules! original_themes {
    ($($name:literal),+ $(,)?) => {
        const BUILT_INS: &[(&str, &str)] = &[
            $(($name, include_str!(concat!("../../Debug/Themes/", $name, ".xml"))),)+
        ];
    };
}

original_themes![
    "Classic",
    "DarkerDitto",
    "MonoDark",
    "Monolight",
    "Nord",
    "Selenized Black",
    "Selenized Dark",
    "Selenized Light",
    "Selenized Strong",
    "Selenized White",
    "Selenized-Dark",
    "Terminal",
];

const DEFAULT_NAMES: &[&str] = &["Ditto", "(Default)", "(Ditto)"];

pub fn is_default_name(name: &str) -> bool {
    DEFAULT_NAMES
        .iter()
        .any(|alias| alias.eq_ignore_ascii_case(name))
}

#[derive(Clone)]
pub struct Themes {
    pub user_directory: PathBuf,
    directories: Vec<PathBuf>,
}

impl Themes {
    pub fn new(user_directory: PathBuf) -> Self {
        let mut directories = std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.join("Themes")))
            .into_iter()
            .collect::<Vec<_>>();
        directories.push(user_directory.clone());
        Self {
            user_directory,
            directories,
        }
    }

    fn files(&self) -> BTreeMap<String, PathBuf> {
        let mut files = BTreeMap::new();
        for directory in &self.directories {
            let Ok(entries) = fs::read_dir(directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
                    && let Some(stem) = path.file_stem().and_then(|name| name.to_str())
                    && !is_default_name(stem)
                    && path.is_file()
                {
                    files.insert(stem.to_ascii_lowercase(), path);
                }
            }
        }
        files
    }

    pub fn names(&self) -> Vec<String> {
        let mut names: BTreeMap<_, _> = BUILT_INS
            .iter()
            .map(|(name, _)| (name.to_ascii_lowercase(), (*name).to_owned()))
            .collect();
        for (key, path) in self.files() {
            if let Some(name) = path.file_stem().and_then(|name| name.to_str()) {
                names.insert(key, name.to_owned());
            }
        }
        names.into_values().collect()
    }

    pub fn load(&self, name: Option<&str>, dark: bool, accent: Option<u32>) -> Result<Palette> {
        let automatic = name.is_none_or(str::is_empty);
        let mut palette = match name.filter(|name| !name.is_empty()) {
            None if dark => self.load_named("DarkerDitto")?,
            None => Palette::default(),
            Some(name) if is_default_name(name) => Palette::default(),
            Some(name) => self.load_named(name)?,
        };
        if let Some(accent) = accent.filter(|_| automatic) {
            palette.pasted = accent;
            palette.search_border = accent;
            palette.search_highlight = accent;
        }
        Ok(palette)
    }

    fn load_named(&self, name: &str) -> Result<Palette> {
        if let Some(path) = self.files().get(&name.to_ascii_lowercase()) {
            return fs::read_to_string(path)
                .map_err(anyhow::Error::from)
                .and_then(|xml| Palette::parse(&xml))
                .with_context(|| format!("Could not load Ditto theme {}", path.display()));
        }
        let (_, xml) = BUILT_INS
            .iter()
            .find(|(built_in, _)| built_in.eq_ignore_ascii_case(name))
            .ok_or_else(|| anyhow!("Ditto theme not found: {name}"))?;
        Palette::parse(xml).with_context(|| format!("Could not load Ditto theme {name}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_original_formats_and_leaves_missing_or_empty_fields_at_default() {
        let theme = Palette::parse(
            r#"
            <Ditto_Theme_File Version="2.5" Author="Ditto">
                <CaptionLeft>RGB(1, 2, 3)</CaptionLeft>
                <CaptionRight>16711680</CaptionRight>
                <ListBoxOddRowsBG>rgb(255)</ListBoxOddRowsBG>
                <ListBoxEvenRowsBG>hSL(120, 100%, 50%)</ListBoxEvenRowsBG>
                <GroupTreeText><![CDATA[#010abc]]></GroupTreeText>
                <ListBoxSelectedBG>RGB(1,2)</ListBoxSelectedBG>
                <CaptionSize>31</CaptionSize>
                <CaptionFontSize />
                <FutureKey>#ffffff</FutureKey>
            </Ditto_Theme_File>
        "#,
        )
        .unwrap();
        assert_eq!(theme.caption_left, 0x010203);
        assert_eq!(theme.caption_right, 0x0000ff);
        assert_eq!(theme.odd_bg, 0xff0000);
        assert_eq!(theme.even_bg, 0x00ff00);
        assert_eq!(theme.group_text, 0x010abc);
        assert_eq!(theme.selected_bg, 0xcccccc);
        assert_eq!(theme.caption_size, 31);
        assert_eq!(theme.caption_font_size, 19);
        assert!(Palette::parse("<Other/>").is_err());
        assert!(Palette::parse("<Ditto_Theme_File>").is_err());
    }

    #[test]
    fn ships_every_original_palette_and_resolves_automatic_and_explicit_default() {
        let themes = Themes {
            user_directory: PathBuf::new(),
            directories: vec![],
        };
        assert_eq!(themes.names().len(), 12);
        for name in themes.names() {
            assert_ne!(
                themes.load(Some(&name), false, None).unwrap(),
                Palette::default(),
                "{name}"
            );
        }
        let automatic = themes.load(None, true, Some(0x123456)).unwrap();
        assert_eq!(automatic.odd_bg, 0x181818);
        assert_eq!(automatic.search_highlight, 0x123456);
        assert_eq!(automatic.search_border, 0x123456);
        assert_eq!(automatic.pasted, 0x123456);
        assert_eq!(
            themes.load(Some("Ditto"), true, Some(0x123456)).unwrap(),
            Palette::default()
        );
    }

    #[test]
    fn resolves_rows_for_selection_focus_and_striping() {
        let palette = Palette::parse("<Ditto_Theme_File><ListBoxSelectedNoFocusText>#123456</ListBoxSelectedNoFocusText></Ditto_Theme_File>").unwrap();
        assert_eq!(palette.row(0, false, false), (0xffffff, 0));
        assert_eq!(palette.row(1, false, true), (0xf3f3f3, 0));
        assert_eq!(palette.row(1, true, false), (0xcccccc, 0x123456));
        assert_eq!(palette.row(1, true, true), (0xcccccc, 0));
    }

    #[test]
    fn discovers_custom_xml_and_reports_invalid_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let themes = Themes {
            user_directory: directory.path().into(),
            directories: vec![directory.path().into()],
        };
        fs::write(
            directory.path().join("Mocha.XML"),
            "<Ditto_Theme_File><MainWindowBG>#112233</MainWindowBG></Ditto_Theme_File>",
        )?;
        fs::write(directory.path().join("Broken.xml"), "<Ditto_Theme_File>")?;
        fs::write(directory.path().join("Ignore.txt"), "")?;
        assert!(themes.names().contains(&"Mocha".into()));
        assert!(!themes.names().contains(&"Ignore".into()));
        assert_eq!(themes.load(Some("mocha"), false, None)?.main_bg, 0x112233);
        assert!(themes.load(Some("Broken"), false, None).is_err());
        assert!(themes.load(Some("../Mocha"), false, None).is_err());
        Ok(())
    }
}
