use ditto_core::rich_text::{RichDocument, TextStyle};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

pub(crate) fn rich_view(doc: &RichDocument, wrap: bool, text_color: u32) -> Div {
    let mut lines = vec![Vec::new()];
    for run in &doc.runs {
        for (index, part) in run.text.split('\n').enumerate() {
            if index > 0 {
                lines.push(Vec::new());
            }
            if !part.is_empty()
                && let Some(line) = lines.last_mut()
            {
                line.push((part, &run.style));
            }
        }
    }
    div()
        .flex()
        .flex_col()
        .children(lines.into_iter().map(|line| {
            let default_size = 13.;
            let size = |style: &TextStyle| {
                style
                    .font_size_pt
                    .map_or(default_size, |pt| (pt * 4. / 3.).clamp(4., 256.))
            };
            let line_size = line.first().map_or(default_size, |(_, style)| size(style));
            if line.iter().all(|(_, style)| size(style) == line_size) {
                let text: String = line.iter().map(|(text, _)| *text).collect();
                let runs = line
                    .iter()
                    .map(|(text, style)| text_run(text, style, text_color))
                    .collect();
                div()
                    .text_size(px(line_size))
                    .when(!wrap, |line| line.whitespace_nowrap())
                    .child(if text.is_empty() {
                        StyledText::new(" ")
                    } else {
                        StyledText::new(text).with_runs(runs)
                    })
            } else {
                div()
                    .flex()
                    .items_baseline()
                    .whitespace_nowrap()
                    .when(wrap, |line| line.flex_wrap())
                    .children(line.into_iter().flat_map(|(text, style)| {
                        text.split_inclusive(char::is_whitespace).map(move |word| {
                            div().flex_shrink_0().text_size(px(size(style))).child(
                                StyledText::new(word.to_owned())
                                    .with_runs(vec![text_run(word, style, text_color)]),
                            )
                        })
                    }))
            }
        }))
}

fn text_run(text: &str, style: &TextStyle, text_color: u32) -> TextRun {
    let mut font = font(
        style
            .font_family
            .as_deref()
            .unwrap_or("Segoe UI")
            .to_owned(),
    );
    if style.bold {
        font.weight = FontWeight::BOLD;
    }
    if style.italic {
        font.style = FontStyle::Italic;
    }
    TextRun {
        len: text.len(),
        font,
        color: rgb(style.color.unwrap_or(text_color)).into(),
        underline: style.underline.then(|| UnderlineStyle {
            thickness: px(1.),
            ..Default::default()
        }),
        strikethrough: style.strikethrough.then(|| StrikethroughStyle {
            thickness: px(1.),
            ..Default::default()
        }),
        background_color: None,
    }
}
