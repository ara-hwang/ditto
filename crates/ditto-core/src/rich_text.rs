use std::fmt::Write;
use std::ops::Range;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub color: Option<u32>,
    pub font_family: Option<String>,
    pub font_size_pt: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RichRun {
    pub text: String,
    pub style: TextStyle,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RichDocument {
    pub runs: Vec<RichRun>,
}

#[derive(Clone, Copy)]
pub enum StyleChange {
    Bold(bool),
    Italic(bool),
    Underline(bool),
    Strikethrough(bool),
    Color(Option<u32>),
    FontSize(Option<f32>),
}

impl StyleChange {
    pub fn apply(self, style: &mut TextStyle) {
        match self {
            Self::Bold(value) => style.bold = value,
            Self::Italic(value) => style.italic = value,
            Self::Underline(value) => style.underline = value,
            Self::Strikethrough(value) => style.strikethrough = value,
            Self::Color(value) => style.color = value,
            Self::FontSize(value) => style.font_size_pt = value,
        }
    }
}

impl RichDocument {
    pub fn from_plain(text: &str) -> Self {
        let mut doc = Self::default();
        doc.push(text, &TextStyle::default());
        doc
    }

    pub fn plain_text(&self) -> String {
        self.runs.iter().map(|run| run.text.as_str()).collect()
    }

    pub fn is_plain(&self) -> bool {
        self.runs
            .iter()
            .all(|run| run.style == TextStyle::default())
    }

    fn push(&mut self, text: &str, style: &TextStyle) {
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.runs.last_mut()
            && last.style == *style
        {
            last.text.push_str(text);
        } else {
            self.runs.push(RichRun {
                text: text.to_owned(),
                style: style.clone(),
            });
        }
    }

    pub fn style_at(&self, range: Range<usize>) -> TextStyle {
        let mut offset = 0;
        let index = if range.is_empty() {
            range.start.saturating_sub(1)
        } else {
            range.start
        };
        self.runs
            .iter()
            .find(|run| {
                offset += run.text.len();
                index < offset
            })
            .or_else(|| self.runs.last())
            .map(|run| run.style.clone())
            .unwrap_or_default()
    }

    pub fn apply_style_change(&mut self, range: Range<usize>, change: StyleChange) {
        let text = self.plain_text();
        if range.is_empty()
            || !text.is_char_boundary(range.start)
            || !text.is_char_boundary(range.end)
        {
            return;
        }
        let mut output = Self::default();
        self.copy_range(0..range.start, &mut output, None);
        self.copy_range(range.clone(), &mut output, Some(change));
        self.copy_range(range.end..text.len(), &mut output, None);
        *self = output;
    }

    fn copy_range(&self, range: Range<usize>, output: &mut Self, change: Option<StyleChange>) {
        let mut offset = 0;
        for run in &self.runs {
            let end = offset + run.text.len();
            let start = range.start.max(offset);
            let stop = range.end.min(end);
            if start < stop {
                let mut style = run.style.clone();
                if let Some(change) = change {
                    change.apply(&mut style);
                }
                output.push(&run.text[start - offset..stop - offset], &style);
            }
            offset = end;
        }
    }

    pub fn sync_plain_text(&mut self, new_plain: &str, pending_style: Option<&TextStyle>) {
        let old = self.plain_text();
        if old == new_plain {
            return;
        }
        let common = |a: char, b: char| (a == b).then_some(a.len_utf8());
        let prefix: usize = old
            .chars()
            .zip(new_plain.chars())
            .map_while(|(a, b)| common(a, b))
            .sum();
        let suffix: usize = old[prefix..]
            .chars()
            .rev()
            .zip(new_plain[prefix..].chars().rev())
            .map_while(|(a, b)| common(a, b))
            .sum();
        let old_end = old.len() - suffix;
        let style = pending_style
            .cloned()
            .unwrap_or_else(|| self.style_at(prefix..old_end));
        let mut output = Self::default();
        self.copy_range(0..prefix, &mut output, None);
        output.push(&new_plain[prefix..new_plain.len() - suffix], &style);
        self.copy_range(old_end..old.len(), &mut output, None);
        *self = output;
    }

    pub fn from_rtf(bytes: &[u8]) -> Self {
        if !bytes.starts_with(br"{\rtf") {
            return Self::default();
        }
        let mut parser = Rtf::default();
        let mut pos = 0;
        while let Some(byte) = bytes.get(pos).copied() {
            pos += 1;
            match byte {
                b'{' => {
                    parser.skip = 0;
                    parser.stack.push(parser.state.clone());
                }
                b'}' => {
                    parser.skip = 0;
                    if let Some(parent) = parser.stack.pop() {
                        parser.state = parent;
                    }
                    if parser.stack.is_empty() {
                        break;
                    }
                }
                b'\\' => {
                    let Some(&symbol) = bytes.get(pos) else { break };
                    pos += 1;
                    match symbol {
                        b'a'..=b'z' | b'A'..=b'Z' => {
                            let start = pos - 1;
                            while bytes.get(pos).is_some_and(u8::is_ascii_alphabetic) {
                                pos += 1;
                            }
                            let word = &bytes[start..pos];
                            let number = pos;
                            if bytes.get(pos) == Some(&b'-') {
                                pos += 1;
                            }
                            while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                                pos += 1;
                            }
                            let value = std::str::from_utf8(&bytes[number..pos])
                                .ok()
                                .and_then(|s| s.parse::<i32>().ok());
                            if bytes.get(pos) == Some(&b' ') {
                                pos += 1;
                            }
                            if word == b"bin" {
                                pos = pos.saturating_add(value.unwrap_or_default().max(0) as usize);
                            } else {
                                parser.control(word, value);
                            }
                        }
                        b'\'' => {
                            if let Some(value) = bytes
                                .get(pos..pos.saturating_add(2))
                                .and_then(|part| std::str::from_utf8(part).ok())
                                .and_then(|part| u8::from_str_radix(part, 16).ok())
                            {
                                pos += 2;
                                parser.character(cp1252(value) as u16);
                            }
                        }
                        b'*' => parser.state.destination = Destination::Skip,
                        b'~' => parser.character(0xa0),
                        b'_' => parser.character(0x2011),
                        b'\\' | b'{' | b'}' => parser.character(u16::from(symbol)),
                        _ => {}
                    }
                }
                b'\r' | b'\n' | 0 => {}
                b';' if parser.state.destination == Destination::Colors => {
                    parser.colors.push(parser.color.take());
                }
                b';' if parser.state.destination == Destination::Fonts => {
                    if let Some(index) = parser.state.font {
                        let name = String::from_utf16_lossy(&parser.font_name);
                        parser.fonts.insert(index, name.trim().to_owned());
                    }
                    parser.font_name.clear();
                }
                _ => parser.character(cp1252(byte) as u16),
            }
        }
        parser.flush();
        parser.doc
    }

    pub fn to_rtf(&self) -> Vec<u8> {
        let mut fonts = vec!["Arial"];
        let mut colors = Vec::new();
        for run in &self.runs {
            if let Some(font) = run.style.font_family.as_deref()
                && !fonts.contains(&font)
            {
                fonts.push(font);
            }
            if let Some(color) = run.style.color
                && !colors.contains(&color)
            {
                colors.push(color);
            }
        }
        let mut output = String::from(r"{\rtf1\ansi\ansicpg1252\deff0\uc1{\fonttbl");
        for (index, font) in fonts.iter().enumerate() {
            let _ = write!(output, r"{{\f{index}\fnil ");
            rtf_text(&mut output, &font.replace([';', '\r', '\n', '\t'], ""));
            output.push_str(";}");
        }
        output.push_str(r"}{\colortbl;");
        for color in &colors {
            let _ = write!(
                output,
                r"\red{}\green{}\blue{};",
                color >> 16 & 255,
                color >> 8 & 255,
                color & 255
            );
        }
        output.push_str("}\r\n");
        for run in &self.runs {
            let style = &run.style;
            output.push_str(r"{\plain");
            for (on, control) in [
                (style.bold, r"\b"),
                (style.italic, r"\i"),
                (style.underline, r"\ul"),
                (style.strikethrough, r"\strike"),
            ] {
                if on {
                    output.push_str(control);
                }
            }
            if let Some(font) = style
                .font_family
                .as_deref()
                .and_then(|font| fonts.iter().position(|f| *f == font))
            {
                let _ = write!(output, r"\f{font}");
            }
            if let Some(size) = style.font_size_pt {
                let _ = write!(output, r"\fs{}", (size * 2.).round().max(1.) as u32);
            }
            if let Some(color) = style
                .color
                .and_then(|color| colors.iter().position(|c| *c == color))
            {
                let _ = write!(output, r"\cf{}", color + 1);
            }
            output.push(' ');
            rtf_text(&mut output, &run.text);
            output.push('}');
        }
        output.push_str("}\0");
        output.into_bytes()
    }
}

fn cp1252(byte: u8) -> char {
    const SPECIAL: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];
    match byte {
        0x80..=0x9f => SPECIAL[(byte - 0x80) as usize],
        _ => char::from(byte),
    }
}

fn rtf_text(out: &mut String, text: &str) {
    for unit in text.encode_utf16() {
        match unit {
            10 => out.push_str("\\par\r\n"),
            9 => out.push_str(r"\tab "),
            92 | 123 | 125 => {
                out.push('\\');
                out.push(char::from(unit as u8));
            }
            32..=126 => out.push(char::from(unit as u8)),
            _ => {
                let _ = write!(out, r"\u{}?", unit as i16);
            }
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Destination {
    #[default]
    Body,
    Skip,
    Fonts,
    Colors,
}

#[derive(Clone)]
struct RtfState {
    style: TextStyle,
    destination: Destination,
    font: Option<i32>,
    unicode_fallback: usize,
}

impl Default for RtfState {
    fn default() -> Self {
        Self {
            style: TextStyle::default(),
            destination: Destination::Body,
            font: None,
            unicode_fallback: 1,
        }
    }
}

#[derive(Default)]
struct Rtf {
    state: RtfState,
    stack: Vec<RtfState>,
    colors: Vec<Option<u32>>,
    color: Option<u32>,
    fonts: std::collections::BTreeMap<i32, String>,
    font_name: Vec<u16>,
    doc: RichDocument,
    units: Vec<u16>,
    units_style: TextStyle,
    skip: usize,
}

impl Rtf {
    fn flush(&mut self) {
        if !self.units.is_empty() {
            self.doc
                .push(&String::from_utf16_lossy(&self.units), &self.units_style);
            self.units.clear();
        }
    }

    fn character(&mut self, unit: u16) {
        if self.skip > 0 {
            self.skip -= 1;
        } else {
            self.unit(unit);
        }
    }

    fn unit(&mut self, unit: u16) {
        match self.state.destination {
            Destination::Body => {
                if self.units_style != self.state.style {
                    self.flush();
                    self.units_style = self.state.style.clone();
                }
                self.units.push(unit);
            }
            Destination::Fonts => self.font_name.push(unit),
            _ => {}
        }
    }

    fn control(&mut self, word: &[u8], value: Option<i32>) {
        let n = value.unwrap_or(1);
        if self.state.destination == Destination::Skip {
            return;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        match word {
            b"uc" => self.state.unicode_fallback = n.max(0) as usize,
            b"u" => {
                self.unit(n as u16);
                self.skip = self.state.unicode_fallback;
            }
            _ => match self.state.destination {
                Destination::Colors => {
                    let shift = match word {
                        b"red" => 16,
                        b"green" => 8,
                        b"blue" => 0,
                        _ => return,
                    };
                    *self.color.get_or_insert(0) |= (n.clamp(0, 255) as u32) << shift;
                }
                Destination::Fonts => {
                    if word == b"f" {
                        self.state.font = Some(n);
                    }
                }
                Destination::Body => match word {
                    b"fonttbl" => self.state.destination = Destination::Fonts,
                    b"colortbl" => self.state.destination = Destination::Colors,
                    b"stylesheet" | b"info" | b"pict" | b"object" | b"header" | b"footer"
                    | b"filetbl" | b"listtable" | b"listoverridetable" | b"generator"
                    | b"fldinst" | b"datastore" | b"themedata" => {
                        self.state.destination = Destination::Skip
                    }
                    b"plain" => self.state.style = TextStyle::default(),
                    b"b" => self.state.style.bold = n != 0,
                    b"i" => self.state.style.italic = n != 0,
                    b"ul" => self.state.style.underline = n != 0,
                    b"ulnone" => self.state.style.underline = false,
                    b"strike" => self.state.style.strikethrough = n != 0,
                    b"cf" => {
                        self.state.style.color = usize::try_from(n)
                            .ok()
                            .and_then(|n| self.colors.get(n).copied().flatten())
                    }
                    b"fs" if n > 0 => self.state.style.font_size_pt = Some(n as f32 / 2.),
                    b"f" => self.state.style.font_family = self.fonts.get(&n).cloned(),
                    b"par" | b"line" => self.character(10),
                    b"tab" => self.character(9),
                    b"emdash" => self.character(0x2014),
                    b"endash" => self.character(0x2013),
                    b"bullet" => self.character(0x2022),
                    _ => {}
                },
                Destination::Skip => {}
            },
        }
    }
}

impl RichDocument {
    pub fn from_html(bytes: &[u8]) -> Self {
        let html = html_fragment(bytes);
        let mut parser = Html::default();
        let mut rest = html.as_ref();
        while !rest.is_empty() {
            if let Some(comment) = rest.strip_prefix("<!--") {
                rest = comment.split_once("-->").map_or("", |(_, after)| after);
            } else if rest.starts_with('<') && tag_end(rest).is_some() {
                let end = tag_end(rest).unwrap_or_default();
                parser.tag(&rest[1..end]);
                rest = &rest[end + 1..];
            } else {
                let end = rest
                    .char_indices()
                    .skip(1)
                    .find(|&(_, ch)| ch == '<')
                    .map_or(rest.len(), |(index, _)| index);
                parser.text(&rest[..end]);
                rest = &rest[end..];
            }
        }
        parser.doc
    }

    pub fn to_cf_html(&self) -> Vec<u8> {
        const PREFIX: &str = "<html><body><!--StartFragment-->";
        const SUFFIX: &str = "<!--EndFragment--></body></html>";
        let header = |start_html, end_html, start_fragment, end_fragment| {
            format!(
                "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n"
            )
        };
        let mut fragment = String::from("<span style=\"white-space:pre-wrap\">");
        for run in &self.runs {
            let style = &run.style;
            let mut css = String::new();
            if style.bold {
                css.push_str("font-weight:bold;");
            }
            if style.italic {
                css.push_str("font-style:italic;");
            }
            if style.underline || style.strikethrough {
                css.push_str("text-decoration:");
                if style.underline {
                    css.push_str("underline");
                }
                if style.underline && style.strikethrough {
                    css.push(' ');
                }
                if style.strikethrough {
                    css.push_str("line-through");
                }
                css.push(';');
            }
            if let Some(color) = style.color {
                let _ = write!(css, "color:#{:06x};", color & 0xffffff);
            }
            if let Some(size) = style.font_size_pt {
                let _ = write!(css, "font-size:{size}pt;");
            }
            if let Some(font) = &style.font_family {
                let font = font.replace(['\\', '"', '\'', ';', '\r', '\n'], "");
                let _ = write!(css, "font-family:'{font}';");
            }
            if !css.is_empty() {
                fragment.push_str("<span style=\"");
                escape_html(&mut fragment, &css, false);
                fragment.push_str("\">");
            }
            escape_html(&mut fragment, &run.text, true);
            if !css.is_empty() {
                fragment.push_str("</span>");
            }
        }
        fragment.push_str("</span>");
        let start_html = header(0, 0, 0, 0).len();
        let start_fragment = start_html + PREFIX.len();
        let end_fragment = start_fragment + fragment.len();
        let end_html = end_fragment + SUFFIX.len();
        format!(
            "{}{PREFIX}{fragment}{SUFFIX}\0",
            header(start_html, end_html, start_fragment, end_fragment)
        )
        .into_bytes()
    }
}

fn html_fragment(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    let mut start = None;
    let mut end = None;
    for line in bytes.split(|&byte| byte == b'\n') {
        let Ok(line) = std::str::from_utf8(line) else {
            break;
        };
        if line.starts_with('<') {
            break;
        }
        if let Some(offset) = line.strip_prefix("StartFragment:") {
            start = offset.trim().parse::<usize>().ok();
        }
        if let Some(offset) = line.strip_prefix("EndFragment:") {
            end = offset.trim().parse::<usize>().ok();
        }
        if let (Some(start), Some(end)) = (start, end)
            && let Some(fragment) = bytes.get(start..end)
        {
            return String::from_utf8_lossy(fragment);
        }
    }
    let html = String::from_utf8_lossy(bytes);
    let html = html.trim_matches('\0').trim_start_matches('\u{feff}');
    if let Some((_, fragment)) = html.split_once("<!--StartFragment-->") {
        return std::borrow::Cow::Owned(
            fragment
                .split_once("<!--EndFragment-->")
                .map_or(fragment, |(fragment, _)| fragment)
                .to_owned(),
        );
    }
    if html.starts_with("Version:")
        && let Some(start) = html.find('<')
    {
        return std::borrow::Cow::Owned(html[start..].to_owned());
    }
    std::borrow::Cow::Owned(html.to_owned())
}

fn escape_html(out: &mut String, text: &str, line_breaks: bool) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' if line_breaks => out.push_str("<br>"),
            _ => out.push(ch),
        }
    }
}

fn decode_entities(text: &str) -> String {
    let mut output = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        output.push_str(before);
        let entity = after
            .bytes()
            .take(16)
            .position(|byte| byte == b';')
            .and_then(|end| {
                let name = &after[..end];
                let ch = match name {
                    "amp" => '&',
                    "lt" => '<',
                    "gt" => '>',
                    "quot" => '"',
                    "apos" => '\'',
                    "nbsp" => '\u{a0}',
                    other => {
                        let numeric = other.strip_prefix('#')?;
                        let value = if let Some(hex) = numeric.strip_prefix(['x', 'X']) {
                            u32::from_str_radix(hex, 16).ok()?
                        } else {
                            numeric.parse().ok()?
                        };
                        char::from_u32(value).filter(|&ch| ch != '\0')?
                    }
                };
                Some((ch, end))
            });
        if let Some((ch, end)) = entity {
            output.push(ch);
            rest = &after[end + 1..];
        } else {
            output.push('&');
            rest = after;
        }
    }
    output.push_str(rest);
    output
}

fn tag_end(text: &str) -> Option<usize> {
    let mut quote = 0;
    for (index, byte) in text.bytes().enumerate().skip(1) {
        if quote != 0 {
            if quote == byte {
                quote = 0;
            }
        } else {
            match byte {
                b'\'' | b'"' => quote = byte,
                b'>' => return Some(index),
                b'<' => return None,
                _ => {}
            }
        }
    }
    None
}

fn attributes(mut text: &str) -> impl Iterator<Item = (&str, String)> {
    std::iter::from_fn(move || {
        text = text.trim_start();
        if text.is_empty() {
            return None;
        }
        let end = text
            .find(|ch: char| ch.is_ascii_whitespace() || ch == '=')
            .unwrap_or(text.len());
        let name = &text[..end];
        text = text[end..].trim_start();
        if let Some(value) = text.strip_prefix('=') {
            let value = value.trim_start();
            let (part, rest) = if let Some(quoted) = value.strip_prefix(['\'', '"']) {
                let delimiter = value.as_bytes()[0] as char;
                quoted.split_once(delimiter).unwrap_or((quoted, ""))
            } else {
                let end = value.find(char::is_whitespace).unwrap_or(value.len());
                value.split_at(end)
            };
            text = rest;
            Some((name, decode_entities(part)))
        } else {
            Some((name, String::new()))
        }
    })
}

#[derive(Clone, Default)]
struct HtmlFrame {
    tag: String,
    style: TextStyle,
    preserve: bool,
    skip: bool,
}

#[derive(Default)]
struct Html {
    doc: RichDocument,
    frames: Vec<HtmlFrame>,
    block_break: bool,
    space: Option<TextStyle>,
}

impl Html {
    fn frame(&self) -> HtmlFrame {
        self.frames.last().cloned().unwrap_or_default()
    }

    fn start_text(&mut self, style: &TextStyle) {
        if self.block_break {
            if self
                .doc
                .runs
                .last()
                .is_some_and(|run| !run.text.ends_with('\n'))
            {
                self.doc.push("\n", style);
            }
            self.block_break = false;
        }
        if let Some(space) = self.space.take()
            && self
                .doc
                .runs
                .last()
                .is_some_and(|run| !run.text.ends_with('\n'))
        {
            self.doc.push(" ", &space);
        }
    }

    fn text(&mut self, text: &str) {
        let frame = self.frame();
        if frame.skip || text.is_empty() {
            return;
        }
        let text = decode_entities(text);
        if frame.preserve {
            self.start_text(&frame.style);
            self.doc.push(&text, &frame.style);
            return;
        }
        for part in text.split_inclusive(|ch: char| ch.is_ascii_whitespace()) {
            let visible = part.trim_end_matches(|ch: char| ch.is_ascii_whitespace());
            if !visible.is_empty() {
                self.start_text(&frame.style);
                self.doc.push(visible, &frame.style);
            }
            if visible.len() != part.len() {
                self.space = Some(frame.style.clone());
            }
        }
    }

    fn tag(&mut self, raw: &str) {
        let raw = raw.trim();
        let name_end = raw.find(char::is_whitespace).unwrap_or(raw.len());
        let name = raw[..name_end].trim_end_matches('/').to_ascii_lowercase();
        let tag = name.trim_start_matches('/');
        let block = matches!(
            tag,
            "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "pre"
        );
        if name.starts_with('/') {
            if let Some(index) = self.frames.iter().rposition(|frame| frame.tag == tag) {
                if block && !self.frame().skip {
                    self.block_break = true;
                    self.space = None;
                }
                self.frames.truncate(index);
            }
            return;
        }
        if tag.is_empty() || tag.starts_with(['!', '?']) {
            return;
        }
        let mut frame = self.frame();
        if tag == "br" {
            if !frame.skip {
                self.space = None;
                self.block_break = false;
                self.doc.push("\n", &frame.style);
            }
            return;
        }
        if matches!(
            tag,
            "img"
                | "input"
                | "meta"
                | "link"
                | "hr"
                | "source"
                | "wbr"
                | "area"
                | "base"
                | "embed"
                | "col"
                | "track"
                | "param"
        ) || raw.ends_with('/')
        {
            return;
        }
        frame.tag = name;
        frame.skip |= matches!(frame.tag.as_str(), "head" | "script" | "style" | "title");
        if !frame.skip {
            if block {
                self.block_break = true;
                self.space = None;
            }
            match frame.tag.as_str() {
                "b" | "strong" => frame.style.bold = true,
                "i" | "em" => frame.style.italic = true,
                "u" => frame.style.underline = true,
                "s" | "strike" | "del" => frame.style.strikethrough = true,
                "pre" => frame.preserve = true,
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    frame.style.bold = true;
                    frame.style.font_size_pt = Some(
                        [24., 18., 14., 12., 10., 8.][(frame.tag.as_bytes()[1] - b'1') as usize],
                    );
                }
                _ => {}
            }
            for (name, value) in attributes(&raw[name_end..]) {
                if name.eq_ignore_ascii_case("style") {
                    apply_css(&mut frame, &value);
                } else if frame.tag == "font" {
                    match name.to_ascii_lowercase().as_str() {
                        "color" => frame.style.color = html_color(&value),
                        "face" => frame.style.font_family = font_family(&value),
                        "size" => {
                            if let Ok(size) = value.parse::<i32>() {
                                let size = if value.starts_with(['+', '-']) {
                                    size.saturating_add(3)
                                } else {
                                    size
                                };
                                frame.style.font_size_pt = Some(
                                    [8., 10., 12., 14., 18., 24., 36.]
                                        [(size.clamp(1, 7) - 1) as usize],
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        self.frames.push(frame);
    }
}

fn apply_css(frame: &mut HtmlFrame, css: &str) {
    for (key, value) in css.split(';').filter_map(|rule| rule.split_once(':')) {
        let value = value.trim();
        let lower = value.to_ascii_lowercase();
        match key.trim().to_ascii_lowercase().as_str() {
            "font-weight" => {
                frame.style.bold = matches!(lower.as_str(), "bold" | "bolder")
                    || lower.parse::<u16>().is_ok_and(|weight| weight >= 600)
            }
            "font-style" => {
                frame.style.italic = lower.starts_with("italic") || lower.starts_with("oblique")
            }
            "text-decoration" | "text-decoration-line" => {
                frame.style.underline = lower
                    .split_ascii_whitespace()
                    .any(|word| word == "underline");
                frame.style.strikethrough = lower
                    .split_ascii_whitespace()
                    .any(|word| word == "line-through");
            }
            "color" => frame.style.color = html_color(&lower),
            "font-size" => {
                let size = lower
                    .strip_suffix("pt")
                    .and_then(|size| size.trim().parse::<f32>().ok())
                    .or_else(|| {
                        lower
                            .strip_suffix("px")
                            .and_then(|size| size.trim().parse::<f32>().ok())
                            .map(|size| size * 0.75)
                    });
                if let Some(size) = size.filter(|size| size.is_finite() && *size > 0.) {
                    frame.style.font_size_pt = Some(size);
                }
            }
            "font-family" => frame.style.font_family = font_family(value),
            "white-space" => {
                frame.preserve = matches!(lower.as_str(), "pre" | "pre-wrap" | "break-spaces")
            }
            _ => {}
        }
    }
}

fn font_family(value: &str) -> Option<String> {
    let value = value.split(',').next()?.trim().trim_matches(['"', '\'']);
    (!value.is_empty()).then(|| value.to_owned())
}

fn html_color(value: &str) -> Option<u32> {
    let lower = value.trim().to_ascii_lowercase();
    let color = lower.as_str();
    if let Some(hex) = color.strip_prefix('#') {
        return match hex.len() {
            3 => {
                let color = u32::from_str_radix(hex, 16).ok()?;
                Some(
                    ((color & 0xf00) * 0x1100)
                        | ((color & 0x0f0) * 0x110)
                        | ((color & 0x00f) * 0x11),
                )
            }
            6 => u32::from_str_radix(hex, 16).ok(),
            _ => None,
        };
    }
    if let Some(rgb) = color
        .strip_prefix("rgb(")
        .and_then(|value| value.strip_suffix(')'))
    {
        let mut channels = rgb
            .split(',')
            .map(|value| value.trim().parse::<u8>().ok().map(u32::from));
        let color = channels.next()?? << 16 | channels.next()?? << 8 | channels.next()??;
        return channels.next().is_none().then_some(color);
    }
    Some(match color {
        "black" => 0x000000,
        "white" => 0xffffff,
        "red" => 0xff0000,
        "blue" => 0x0000ff,
        "green" => 0x008000,
        "orange" => 0xffa500,
        "purple" => 0x800080,
        "yellow" => 0xffff00,
        "gray" | "grey" => 0x808080,
        "silver" => 0xc0c0c0,
        "maroon" => 0x800000,
        "fuchsia" | "magenta" => 0xff00ff,
        "lime" => 0x00ff00,
        "olive" => 0x808000,
        "navy" => 0x000080,
        "teal" => 0x008080,
        "aqua" | "cyan" => 0x00ffff,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RichDocument {
        let mut doc = RichDocument::from_plain("Plain ");
        doc.push(
            "日本語 😀 {x}\\\t\n  <&>",
            &TextStyle {
                bold: true,
                italic: true,
                underline: true,
                strikethrough: true,
                color: Some(0x2277bb),
                font_size_pt: Some(14.),
                font_family: Some("Segoe UI".into()),
            },
        );
        doc.push("end", &TextStyle::default());
        doc
    }

    #[test]
    fn windows_codecs_round_trip_unicode_whitespace_and_styles() {
        let doc = sample();
        assert_eq!(RichDocument::from_rtf(&doc.to_rtf()), doc);
        assert_eq!(RichDocument::from_html(&doc.to_cf_html()), doc);
        let html = doc.to_cf_html();
        assert!(html.starts_with(b"Version:0.9\r\nStartHTML:000000"));
        assert_eq!(RichDocument::from_html(b"Version:0.9\r\nStartFragment:-1\r\nEndFragment:-1\r\n<html><!--StartFragment--><em>&#x1F600;</em><!--EndFragment--></html>").runs[0].text, "😀");
    }

    #[test]
    fn rtf_scopes_styles_and_skips_destinations_and_unicode_fallback() {
        let doc = RichDocument::from_rtf(br"{\rtf1{\info skipped}{\*\custom invisible}\uc2 A{\b \'80\u233xx}\ul\strike X\ulnone\strike0\line\{Y\}}");
        assert_eq!(doc.plain_text(), "A€éX\n{Y}");
        assert!(doc.runs[1].style.bold);
        assert!(doc.runs[2].style.underline && doc.runs[2].style.strikethrough);
        assert_eq!(doc.runs[3].style, TextStyle::default());
        assert!(RichDocument::from_rtf(b"not RTF").runs.is_empty());
        assert!(RichDocument::from_rtf(b"").runs.is_empty());
    }

    #[test]
    fn html_keeps_nested_styles_and_breaks_but_not_head_content() {
        let doc = RichDocument::from_html(br##"<html><head><style>b{}</style></head><p>one <strong><i>two</i></strong></p><div><font color="#abc" face="Arial" size="4">&lt;&nbsp;&#39;</font><br>last</div></html>"##);
        assert_eq!(doc.plain_text(), "one two\n<\u{a0}'\nlast");
        let style = doc.style_at(4..7);
        assert!(style.bold && style.italic);
        let style = doc.style_at(8..9);
        assert_eq!(style.color, Some(0xaabbcc));
        assert_eq!(style.font_size_pt, Some(14.));
        assert_eq!(style.font_family.as_deref(), Some("Arial"));
        assert!(RichDocument::from_html(b"<!--truncated").runs.is_empty());
        assert!(RichDocument::from_html(b"").runs.is_empty());
    }

    #[test]
    fn range_edits_normalize_and_preserve_untouched_runs() {
        let mut doc = RichDocument::from_plain("aé🙂z");
        doc.apply_style_change(1..3, StyleChange::Bold(true));
        doc.apply_style_change(3..7, StyleChange::Bold(true));
        assert_eq!(doc.runs[1].text, "é🙂");
        doc.apply_style_change(2..3, StyleChange::Bold(false));
        doc.apply_style_change(3..3, StyleChange::Bold(false));
        assert!(doc.runs[1].style.bold);
        let pending = TextStyle {
            italic: true,
            ..Default::default()
        };
        doc.sync_plain_text("aéΩ🙂z", Some(&pending));
        assert_eq!(doc.runs[2].text, "Ω");
        assert_eq!(doc.runs[2].style, pending);
        assert!(doc.runs[3].style.bold);
        doc.sync_plain_text("aé🙂z", None);
        assert_eq!(doc.runs[1].text, "é🙂");
        doc.sync_plain_text("", None);
        assert!(doc.runs.is_empty() && doc.is_plain());
    }
}
