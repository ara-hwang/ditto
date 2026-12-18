//! Sends the selected clips' text to a web search, a translation, a QR
//! code or a new mail, like original Ditto's Export To … actions.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SendTarget {
    QrCode,
    Translate,
    WebSearch,
    Email,
    Gmail,
}

impl QuickPaste {
    /// The text of the selected clips, joined with the multi-paste
    /// separator as a multi-clip paste joins them.
    fn selected_text(&self) -> Option<String> {
        let ids = self.selected_clip_ids();
        let history = self.history.borrow();
        let mut parts: Vec<String> = ids
            .iter()
            .filter_map(|&id| history.text(id).ok().flatten())
            .filter(|text| !text.is_empty())
            .collect();
        if parts.is_empty() {
            return None;
        }
        let settings = self.settings.borrow();
        if settings.multi_paste_reverse {
            parts.reverse();
        }
        Some(parts.join(&ditto_core::paste::separator(
            &settings.multi_paste_separator,
        )))
    }

    pub(super) fn send_selection(
        &mut self,
        target: SendTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = self.selected_text() else {
            let message = self.language.borrow().send_needs_text();
            self.show_error(message, cx);
            return;
        };
        if target == SendTarget::QrCode && self.settings.borrow().qr_code_url.trim().is_empty() {
            self.show_qr_code(&text, window, cx);
            return;
        }
        let url = {
            let settings = self.settings.borrow();
            match target {
                SendTarget::QrCode => share::fill_url(&settings.qr_code_url, &text),
                SendTarget::Translate => share::fill_url(&settings.translate_url, &text),
                SendTarget::WebSearch => share::fill_url(&settings.web_search_url, &text),
                SendTarget::Gmail => share::fill_url(share::GMAIL_URL, &text),
                SendTarget::Email => Some(share::mailto_body(&text)),
            }
        };
        let Some(url) = url else {
            let message = self.language.borrow().send_bad_address();
            self.show_error(message, cx);
            return;
        };
        cx.open_url(&url);
        if !self.settings.borrow().quick_paste.always_on_top {
            self.dismiss(window, cx, false);
        }
    }

    fn show_qr_code(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let png = match crate::qr::png(text) {
            Ok(png) => png,
            Err(error) => {
                crate::log_error!("Could not make a QR code: {error}");
                let message = self.language.borrow().qr_code_too_long();
                self.show_error(message, cx);
                return;
            }
        };
        let picture = Arc::new(Image::from_bytes(ImageFormat::Png, png));
        let lang = self.language.borrow().clone();
        let caption: String = text
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(80)
            .collect();
        window.open_alert_dialog(cx, move |alert, _, _| {
            alert
                .centered()
                .title(lang.view_as_qr_code())
                .ok_text(lang.editor_close())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.))
                        .child(img(picture.clone()).size(px(260.)))
                        .child(div().text_size(px(12.)).truncate().child(caption.clone())),
                )
        });
    }
}
