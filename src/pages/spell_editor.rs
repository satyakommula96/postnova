// SPDX-License-Identifier: GPL-3.0-only

//! The text editor of the composer, with misspelled words underlined.
//!
//! The toolkit's editor can colour words but not underline them, and does
//! not tell where its text is. So the text is kept twice: in the editor,
//! and in a twin laid out the same and given every action the editor gets,
//! which is asked where the words are.

use std::cell::RefCell;
use std::ops::Range;
use std::sync::Arc;

use cosmic::iced::advanced::text::editor::{Editor as _, Line};
use cosmic::iced::advanced::text::{LineHeight, Renderer as _, Wrapping, highlighter};
use cosmic::iced::advanced::widget::{Operation, Tree, Widget};
use cosmic::iced::advanced::{
    Clipboard, Layout, Renderer as _, Shell, graphics, layout, overlay, renderer,
};
use cosmic::iced::widget::text_editor::{self, Action, Content, Cursor, Edit, Position};
use cosmic::iced::{
    Element, Event, Length, Padding, Point, Rectangle, Size, Vector, keyboard, mouse,
};
use cosmic::{Renderer, Theme};
use graphics::text::cosmic_text;

use crate::spelling::Checker;

/// The message being written.
pub struct Body {
    content: Content<Renderer>,
    twin: RefCell<graphics::text::Editor>,
    checker: Option<Arc<Checker>>,
    /// The misspelled words of each line.
    wrong: Vec<Vec<Range<usize>>>,
    /// The last thing done was typing: the word at the cursor is not
    /// finished.
    typing: bool,
}

impl Body {
    pub fn with_text(text: &str) -> Self {
        Self {
            content: Content::with_text(text),
            twin: RefCell::new(graphics::text::Editor::with_text(text)),
            checker: None,
            wrong: Vec::new(),
            typing: false,
        }
    }

    /// Another text, checked the same.
    pub fn set_text(&mut self, text: &str) {
        let checker = self.checker.take();
        *self = Self::with_text(text);
        self.set_checker(checker);
    }

    pub fn checker(&self) -> Option<&Arc<Checker>> {
        self.checker.as_ref()
    }

    pub fn set_checker(&mut self, checker: Option<Arc<Checker>>) {
        self.checker = checker;
        self.check();
    }

    /// Looks for misspelled words anew.
    pub fn check(&mut self) {
        self.wrong = match &self.checker {
            Some(checker) => checker.misspelled(self.content.lines().map(|l| l.text)),
            None => Vec::new(),
        };
    }

    pub fn perform(&mut self, action: Action) {
        let edited = action.is_edit();
        match &action {
            Action::Edit(Edit::Insert(_) | Edit::Backspace | Edit::Delete) => self.typing = true,
            Action::Scroll { .. } => {}
            _ => self.typing = false,
        }
        self.twin.get_mut().perform(action.clone());
        self.content.perform(action);
        if edited {
            self.check();
        }
    }

    /// Puts `text` in the place of part of a line.
    pub fn replace(&mut self, line: usize, range: Range<usize>, text: &str) {
        let place = |column| Position { line, column };
        let cursor = Cursor {
            position: place(range.end),
            selection: Some(place(range.start)),
        };
        self.twin.get_mut().move_to(cursor);
        self.content.move_to(cursor);
        self.perform(Action::Edit(Edit::Paste(Arc::new(text.to_owned()))));
    }

    pub fn text(&self) -> String {
        self.content.text()
    }

    pub fn selection(&self) -> Option<String> {
        self.content.selection()
    }

    pub fn cursor(&self) -> Cursor {
        self.content.cursor()
    }

    pub fn line(&self, index: usize) -> Option<Line<'_>> {
        self.content.line(index)
    }

    /// The misspelled words in view, and where they are in the editor.
    fn marks(&self) -> Vec<Mark> {
        if self.wrong.iter().all(Vec::is_empty) {
            return Vec::new();
        }
        let cursor = self.content.cursor().position;
        let twin = self.twin.borrow();
        let mut marks = Vec::new();
        for run in twin.buffer().layout_runs() {
            for word in self.wrong.get(run.line_i).into_iter().flatten() {
                if self.typing && cursor.line == run.line_i && cursor.column == word.end {
                    continue;
                }
                let place = |index| cosmic_text::Cursor::new(run.line_i, index);
                for (x, width) in run.highlight(place(word.start), place(word.end)) {
                    if width > 0.0 {
                        marks.push(Mark {
                            line: run.line_i,
                            word: word.clone(),
                            bounds: Rectangle {
                                x,
                                y: run.line_top,
                                width,
                                height: run.line_height,
                            },
                            baseline: run.line_y,
                        });
                    }
                }
            }
        }
        marks
    }
}

/// A misspelled word (or the part of it on one row).
#[derive(Debug, Clone, PartialEq)]
struct Mark {
    line: usize,
    word: Range<usize>,
    bounds: Rectangle,
    /// What the letters stand on.
    baseline: f32,
}

/// A misspelled word that was right-clicked.
#[derive(Debug, Clone, PartialEq)]
pub struct Misspelled {
    pub line: usize,
    pub range: Range<usize>,
    pub word: String,
    /// Just under it, from the editor's corner.
    pub below: Point,
}

/// The editor for a [`Body`]. `on_right_click` gets the misspelled word
/// under the pointer, if there is one, and nothing when Escape closes the
/// menu that came of it (`menu_open`).
pub fn spell_editor<'a, Message: Clone + 'a>(
    body: &'a Body,
    padding: impl Into<Padding>,
    editor: impl FnOnce(
        text_editor::TextEditor<'a, highlighter::PlainText, Message, Theme, Renderer>,
    )
        -> text_editor::TextEditor<'a, highlighter::PlainText, Message, Theme, Renderer>,
    menu_open: bool,
    on_right_click: impl Fn(Option<Misspelled>) -> Message + 'a,
) -> Element<'a, Message, Theme, Renderer> {
    let padding = padding.into();
    // What decides where the text is, the same for the twin.
    let editor = editor(text_editor::TextEditor::new(&body.content))
        .padding(padding)
        .line_height(LineHeight::default())
        .wrapping(Wrapping::default())
        .height(Length::Fill);
    Element::new(SpellEditor {
        body,
        padding,
        editor: editor.into(),
        menu_open,
        on_right_click: Box::new(on_right_click),
    })
}

struct SpellEditor<'a, Message> {
    body: &'a Body,
    padding: Padding,
    editor: Element<'a, Message, Theme, Renderer>,
    menu_open: bool,
    on_right_click: Box<dyn Fn(Option<Misspelled>) -> Message + 'a>,
}

impl<Message: Clone> Widget<Message, Theme, Renderer> for SpellEditor<'_, Message> {
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.editor)]
    }

    fn diff(&mut self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_mut(&mut self.editor));
    }

    fn size(&self) -> Size<Length> {
        self.editor.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let node = self
            .editor
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits);
        self.body.twin.borrow_mut().update(
            layout::Limits::new(Size::ZERO, node.size())
                .shrink(self.padding)
                .max(),
            renderer.default_font(),
            renderer.default_size(),
            LineHeight::default(),
            Wrapping::default(),
            &mut highlighter::PlainText,
        );
        node
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.editor
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if self.menu_open
            && let Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Escape),
                ..
            }) = event
        {
            shell.publish((self.on_right_click)(None));
            shell.capture_event();
            return;
        }
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) = event
            && let Some(at) = cursor.position_in(layout.bounds())
        {
            let corner = Vector::new(self.padding.left, self.padding.top);
            let found = self
                .body
                .marks()
                .into_iter()
                .find(|m| m.bounds.contains(at - corner))
                .and_then(|m| {
                    let word = self.body.line(m.line)?.text.get(m.word.clone())?.to_owned();
                    Some(Misspelled {
                        line: m.line,
                        range: m.word,
                        word,
                        below: Point::new(m.bounds.x, m.bounds.y + m.bounds.height) + corner,
                    })
                });
            let hit = found.is_some();
            shell.publish((self.on_right_click)(found));
            if hit {
                shell.capture_event();
                return;
            }
        }
        self.editor.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.editor.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.editor.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        // A row of dots under each word.
        const DOT: f32 = 2.0;
        let text = layout.bounds().shrink(self.padding);
        let color: cosmic::iced::Color = theme.cosmic().destructive.base.into();
        for mark in self.body.marks() {
            let y = text.y + mark.baseline + DOT;
            let left = text.x + mark.bounds.x;
            let mut x = left;
            while x < left + mark.bounds.width {
                let dot = Rectangle::new(Point::new(x, y), Size::new(DOT, DOT));
                if let Some(bounds) = text.intersection(&dot) {
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds,
                            border: cosmic::iced::Border {
                                radius: (DOT / 2.0).into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                        color,
                    );
                }
                x += DOT * 2.0;
            }
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.editor.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic::iced::widget::text_editor::Motion;

    fn body(text: &str) -> Body {
        let mut body = Body::with_text(text);
        body.set_checker(Some(Arc::new(crate::spelling::tests::checker(None))));
        lay_out(&body, 120.0, 60.0);
        body
    }

    fn lay_out(body: &Body, width: f32, height: f32) {
        body.twin.borrow_mut().update(
            Size::new(width, height),
            cosmic::iced::Font::DEFAULT,
            14.0.into(),
            LineHeight::default(),
            Wrapping::default(),
            &mut highlighter::PlainText,
        );
    }

    fn marked(body: &Body) -> Vec<String> {
        body.marks()
            .into_iter()
            .map(|m| body.line(m.line).unwrap().text[m.word].to_owned())
            .collect()
    }

    #[test]
    fn misspelled_words_are_marked_where_they_are() {
        let body = body("the wrld\nhwllo");
        let marks = body.marks();
        assert_eq!(marked(&body), ["wrld", "hwllo"]);
        assert!(marks[0].bounds.x > 10.0, "after the first word");
        assert_eq!(marks[1].bounds.x, 0.0);
        assert!(marks[1].bounds.y >= marks[0].bounds.y + marks[0].bounds.height);
    }

    #[test]
    fn the_word_being_typed_is_not_marked_yet() {
        let mut body = body("");
        for c in "the wrl".chars() {
            body.perform(Action::Edit(Edit::Insert(c)));
        }
        lay_out(&body, 120.0, 60.0);
        assert!(marked(&body).is_empty());
        body.perform(Action::Edit(Edit::Insert(' ')));
        lay_out(&body, 120.0, 60.0);
        assert_eq!(marked(&body), ["wrl"]);
        // Back at its end without typing: still wrong.
        body.perform(Action::Move(Motion::Left));
        assert_eq!(marked(&body), ["wrl"]);
    }

    #[test]
    fn a_correction_replaces_only_the_word() {
        let mut body = body("the wrld, hello\nwrld");
        body.replace(0, 4..8, "fox");
        assert_eq!(body.text(), "the fox, hello\nwrld");
        assert_eq!(body.twin.borrow().line(0).unwrap().text, "the fox, hello");
        assert_eq!(body.cursor().position, Position { line: 0, column: 7 });
        lay_out(&body, 120.0, 60.0);
        assert_eq!(marked(&body), ["wrld"]);
    }

    #[test]
    fn only_words_in_view_are_marked_after_scrolling() {
        let lines: Vec<String> = (0..40).map(|_| "wrld".to_owned()).collect();
        let mut body = body(&lines.join("\n"));
        let first = |b: &Body| b.marks().first().map(|m| m.line);
        assert_eq!(first(&body), Some(0));
        body.perform(Action::Scroll { lines: 10 });
        lay_out(&body, 120.0, 60.0);
        assert_eq!(first(&body), Some(10));
        assert!(body.marks().len() < 6);
    }
}
