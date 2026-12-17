// SPDX-License-Identifier: GPL-3.0-only

//! A message's source: its headers and text exactly as they arrived, in
//! place of the conversation until closed.

use cosmic::iced::widget::text_editor;
use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::models::MessageId;

use crate::app::Message;
use crate::fl;

/// More than this is mostly attachments, which take long to lay out.
const SHOWN: usize = 200_000;

pub struct Source {
    pub id: MessageId,
    /// All of it, for copying.
    pub text: String,
    /// What is shown, to read and select.
    pub editor: text_editor::Content,
    cut: bool,
}

impl Source {
    pub fn new(id: MessageId, raw: &[u8]) -> Self {
        let text = String::from_utf8_lossy(raw).replace("\r\n", "\n");
        let shown = start_of(&text, SHOWN);
        Self {
            id,
            editor: text_editor::Content::with_text(shown),
            cut: shown.len() < text.len(),
            text,
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let bar = widget::row::with_capacity(4)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .push(
                widget::button::icon(icon::from_name("go-previous-symbolic"))
                    .tooltip(fl!("close"))
                    .on_press(Message::CloseSource),
            )
            .push(
                widget::container(
                    widget::text::title4(fl!("message-source"))
                        .wrapping(cosmic::iced::widget::text::Wrapping::None),
                )
                .width(Length::Fill)
                .clip(true),
            )
            .push(
                widget::button::icon(icon::from_name("edit-copy-symbolic"))
                    .tooltip(fl!("copy-all"))
                    .on_press(Message::CopySource),
            )
            .push(
                widget::button::icon(icon::from_name("document-save-symbolic"))
                    .tooltip(fl!("save-as-eml"))
                    .on_press(Message::SaveEml(self.id)),
            );
        let text = text_editor(&self.editor)
            .on_action(Message::SourceAction)
            .font(cosmic::font::mono())
            .size(13)
            .padding(0)
            .height(Length::Fill)
            .class(cosmic::theme::iced::TextEditor::Custom(Box::new(
                super::reader::selectable_style,
            )));
        widget::column::with_capacity(3)
            .spacing(spacing.space_s)
            .padding([spacing.space_s, spacing.space_l])
            .push(bar)
            .push_maybe(
                self.cut
                    .then(|| widget::text::caption(fl!("message-source-cut"))),
            )
            .push(text)
            .into()
    }
}

/// The first `max` bytes of `text`, or a little less so as not to split a
/// letter.
fn start_of(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_sources_are_cut_between_letters() {
        assert_eq!(start_of("abc", 10), "abc");
        assert_eq!(start_of("abc", 2), "ab");
        assert_eq!(start_of("aé", 2), "a");
        let source = Source::new(1, &b"A: b\r\n\r\n".repeat(SHOWN / 4));
        assert!(source.cut);
        assert!(source.text.starts_with("A: b\n\nA: b"));
        assert!(!Source::new(1, b"A: b\r\n\r\n\xff").cut);
    }
}
