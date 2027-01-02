// SPDX-License-Identifier: GPL-3.0-only

//! A long list inside a scrollable that makes only the rows on screen.
//!
//! The toolkit's column makes every row, seen or not, and 500 messages
//! took some 40 MB that way. Here a row is made when it comes near the
//! visible part and dropped when it is far from it. The list still is as
//! tall as all its rows, so the scrollbar is right: a row not made yet
//! counts as tall as the last one of its kind.

use std::collections::HashMap;
use std::hash::Hash;

use cosmic::iced::advanced::widget::{Operation, Tree, Widget, tree};
use cosmic::iced::advanced::{Clipboard, Layout, Shell, layout, overlay, renderer};
use cosmic::iced::{Element, Event, Length, Padding, Point, Rectangle, Size, Vector, mouse};

/// How far above and below the visible part rows are made, so that not
/// every turn of the wheel makes new ones.
const MARGIN: f32 = 400.0;
/// The visible height until the first event tells it.
const FIRST_HEIGHT: f32 = 1200.0;
/// A row's height until one of its kind was laid out.
const FIRST_ROW: f32 = 60.0;

/// What a row is, whatever its place in the list. `kind` groups rows that
/// are about as tall as each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key<Id> {
    pub id: Id,
    pub kind: u8,
}

pub struct LazyRows<'a, Id, Message, Theme, Renderer> {
    keys: Vec<Key<Id>>,
    make: Box<dyn Fn(usize) -> Element<'a, Message, Theme, Renderer> + 'a>,
    spacing: f32,
    padding: Padding,
    /// A row kept although it is out of sight.
    keep: Option<Key<Id>>,
    /// The places of the rows made, in order, and the rows.
    places: Vec<usize>,
    rows: Vec<Element<'a, Message, Theme, Renderer>>,
}

struct State<Id> {
    /// The rows made, as the tree's children are in order.
    made: Vec<Key<Id>>,
    heights: HashMap<Key<Id>, f32>,
    /// The height of the last row laid out, by kind.
    typical: HashMap<u8, f32>,
    /// Top and height of the visible part, from the top of the list.
    visible: (f32, f32),
}

impl<'a, Id, Message, Theme, Renderer> LazyRows<'a, Id, Message, Theme, Renderer>
where
    Id: Copy + Eq + Hash + 'static,
    Renderer: renderer::Renderer,
{
    pub fn new(
        keys: Vec<Key<Id>>,
        make: impl Fn(usize) -> Element<'a, Message, Theme, Renderer> + 'a,
    ) -> Self {
        Self {
            keys,
            make: Box::new(make),
            spacing: 0.0,
            padding: Padding::ZERO,
            keep: None,
            places: Vec::new(),
            rows: Vec::new(),
        }
    }

    pub fn spacing(mut self, spacing: impl Into<f32>) -> Self {
        self.spacing = spacing.into();
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.padding = padding.into();
        self
    }

    /// Keeps this row while it is scrolled away: its menu is open.
    pub fn keep(mut self, key: Option<Key<Id>>) -> Self {
        self.keep = key;
        self
    }

    /// Where each row starts, and how tall the list is.
    fn tops(&self, state: &State<Id>) -> (Vec<f32>, f32) {
        let mut y = self.padding.top;
        let tops = self
            .keys
            .iter()
            .map(|key| {
                let top = y;
                y += state.height(key) + self.spacing;
                top
            })
            .collect();
        let gap = if self.keys.is_empty() {
            0.0
        } else {
            self.spacing
        };
        (tops, y - gap + self.padding.bottom)
    }

    /// The places of the rows within `margin` of the visible part.
    fn near(&self, state: &State<Id>, margin: f32) -> Vec<usize> {
        let (tops, total) = self.tops(state);
        let (top, height) = state.visible;
        // The list may have become shorter than where it was scrolled to.
        let top = top.min(total - height).max(0.0);
        (0..self.keys.len())
            .filter(|&i| {
                let end = tops[i] + state.height(&self.keys[i]);
                (end >= top - margin && tops[i] <= top + height + margin)
                    || self.keep == Some(self.keys[i])
            })
            .collect()
    }

    /// Makes the rows that came near and drops those now far away. A row
    /// keeps its state (hovered, menu open) wherever it moved to.
    fn arrange(&mut self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<State<Id>>();
        let wanted = self.near(state, MARGIN);
        if wanted == self.places && state.made.len() == wanted.len() {
            return;
        }
        let mut trees: HashMap<Key<Id>, Tree> = state
            .made
            .drain(..)
            .zip(std::mem::take(&mut tree.children))
            .collect();
        let mut rows: HashMap<usize, _> = self
            .places
            .drain(..)
            .zip(std::mem::take(&mut self.rows))
            .collect();
        for &i in &wanted {
            let key = self.keys[i];
            let before = trees.remove(&key);
            let (row, child) = match (rows.remove(&i), before) {
                (Some(row), Some(child)) => (row, child),
                (row, before) => {
                    let mut row = row.unwrap_or_else(|| (self.make)(i));
                    let mut child = before.unwrap_or_else(|| Tree::new(&row));
                    child.diff(&mut row);
                    (row, child)
                }
            };
            self.rows.push(row);
            tree.children.push(child);
            state.made.push(key);
        }
        self.places = wanted;
    }
}

impl<Id: Copy + Eq + Hash> State<Id> {
    fn height(&self, key: &Key<Id>) -> f32 {
        self.heights
            .get(key)
            .or_else(|| self.typical.get(&key.kind))
            .copied()
            .unwrap_or(FIRST_ROW)
    }
}

impl<Id, Message, Theme, Renderer> Widget<Message, Theme, Renderer>
    for LazyRows<'_, Id, Message, Theme, Renderer>
where
    Id: Copy + Eq + Hash + 'static,
    Renderer: renderer::Renderer,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State<Id>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::<Id> {
            made: Vec::new(),
            heights: HashMap::new(),
            typical: HashMap::new(),
            visible: (0.0, FIRST_HEIGHT),
        })
    }

    fn diff(&mut self, tree: &mut Tree) {
        self.arrange(tree);
        let keys: std::collections::HashSet<_> = self.keys.iter().collect();
        let state = tree.state.downcast_mut::<State<Id>>();
        state.heights.retain(|key, _| keys.contains(key));
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let width = limits.max().width;
        let inside = layout::Limits::new(
            Size::ZERO,
            Size::new((width - self.padding.x()).max(0.0), f32::INFINITY),
        );
        let mut nodes = Vec::new();
        // Rows can turn out shorter than thought, and leave room for more.
        for _ in 0..3 {
            self.arrange(tree);
            nodes = self
                .rows
                .iter_mut()
                .zip(&mut tree.children)
                .map(|(row, child)| row.as_widget_mut().layout(child, renderer, &inside))
                .collect::<Vec<_>>();
            let state = tree.state.downcast_mut::<State<Id>>();
            for (key, node) in state.made.iter().zip(&nodes) {
                state.heights.insert(*key, node.size().height);
                state.typical.insert(key.kind, node.size().height);
            }
            if self
                .near(state, 0.0)
                .iter()
                .all(|i| self.places.binary_search(i).is_ok())
            {
                break;
            }
        }
        let (tops, total) = self.tops(tree.state.downcast_ref::<State<Id>>());
        let nodes = nodes
            .into_iter()
            .zip(&self.places)
            .map(|(node, &i)| node.move_to(Point::new(self.padding.left, tops[i])))
            .collect();
        layout::Node::with_children(Size::new(width, total), nodes)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.container(None, layout.bounds());
        operation.traverse(&mut |operation| {
            for ((row, child), place) in self
                .rows
                .iter_mut()
                .zip(&mut tree.children)
                .zip(layout.children())
            {
                row.as_widget_mut().operate(
                    child,
                    place.with_virtual_offset(layout.virtual_offset()),
                    renderer,
                    operation,
                );
            }
        });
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
        for ((row, child), place) in self
            .rows
            .iter_mut()
            .zip(&mut tree.children)
            .zip(layout.children())
        {
            row.as_widget_mut().update(
                child,
                event,
                place.with_virtual_offset(layout.virtual_offset()),
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
        // Every frame starts with an event, so a row that scrolled into
        // view is made before the frame is drawn.
        let state = tree.state.downcast_mut::<State<Id>>();
        state.visible = (viewport.y - layout.bounds().y, viewport.height);
        let missing = self
            .near(state, 0.0)
            .iter()
            .any(|i| self.places.binary_search(i).is_err());
        if missing {
            shell.invalidate_layout();
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.rows
            .iter()
            .zip(&tree.children)
            .zip(layout.children())
            .map(|((row, child), place)| {
                row.as_widget().mouse_interaction(
                    child,
                    place.with_virtual_offset(layout.virtual_offset()),
                    cursor,
                    viewport,
                    renderer,
                )
            })
            .max()
            .unwrap_or_default()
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
        for ((row, child), place) in self
            .rows
            .iter()
            .zip(&tree.children)
            .zip(layout.children())
            .filter(|(_, place)| place.bounds().intersects(viewport))
        {
            row.as_widget().draw(
                child,
                renderer,
                theme,
                style,
                place.with_virtual_offset(layout.virtual_offset()),
                cursor,
                viewport,
            );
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
        overlay::from_children(
            &mut self.rows,
            tree,
            layout,
            renderer,
            viewport,
            translation,
        )
    }

    fn a11y_nodes(
        &self,
        layout: Layout<'_>,
        tree: &Tree,
        cursor: mouse::Cursor,
    ) -> iced_accessibility::A11yTree {
        iced_accessibility::A11yTree::join(
            self.rows
                .iter()
                .zip(&tree.children)
                .zip(layout.children())
                .map(|((row, child), place)| {
                    row.as_widget().a11y_nodes(
                        place.with_virtual_offset(layout.virtual_offset()),
                        child,
                        cursor,
                    )
                }),
        )
    }

    fn drag_destinations(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        rectangles: &mut cosmic::iced::advanced::clipboard::DndDestinationRectangles,
    ) {
        for ((row, child), place) in self.rows.iter().zip(&tree.children).zip(layout.children()) {
            row.as_widget().drag_destinations(
                child,
                place.with_virtual_offset(layout.virtual_offset()),
                renderer,
                rectangles,
            );
        }
    }
}

impl<'a, Id, Message, Theme, Renderer> From<LazyRows<'a, Id, Message, Theme, Renderer>>
    for Element<'a, Message, Theme, Renderer>
where
    Id: Copy + Eq + Hash + 'static,
    Message: 'a,
    Theme: 'a,
    Renderer: renderer::Renderer + 'a,
{
    fn from(rows: LazyRows<'a, Id, Message, Theme, Renderer>) -> Self {
        Self::new(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic::iced::advanced::clipboard;
    use cosmic::iced::widget::Space;

    type Rows<'a> = LazyRows<'a, usize, (), cosmic::Theme, ()>;

    /// `count` rows, 50 px tall but for every tenth, which has 90.
    fn rows<'a>(ids: impl IntoIterator<Item = usize>) -> Rows<'a> {
        let keys: Vec<_> = ids.into_iter().map(|id| Key { id, kind: 0 }).collect();
        let ids: Vec<_> = keys.iter().map(|k| k.id).collect();
        LazyRows::new(keys, move |i| {
            Space::new()
                .width(Length::Fill)
                .height(if ids[i] % 10 == 9 { 90.0 } else { 50.0 })
                .into()
        })
        .spacing(4.0_f32)
        .padding(8.0)
    }

    fn lay_out(list: &mut Rows<'_>, tree: &mut Tree) -> layout::Node {
        let limits = layout::Limits::new(Size::ZERO, Size::new(300.0, f32::INFINITY));
        list.layout(tree, &(), &limits)
    }

    /// What a frame does: tells the list where it is scrolled to, and
    /// lays it out again if it asks for that.
    fn scroll(list: &mut Rows<'_>, tree: &mut Tree, node: &mut layout::Node, y: f32) {
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        list.update(
            tree,
            &Event::Window(cosmic::iced::window::Event::RedrawRequested(
                std::time::Instant::now(),
            )),
            Layout::new(node),
            mouse::Cursor::Unavailable,
            &(),
            &mut clipboard::Null,
            &mut shell,
            &Rectangle::new(Point::new(0.0, y), Size::new(300.0, 600.0)),
        );
        if shell.is_layout_invalid() {
            *node = lay_out(list, tree);
        }
    }

    /// No part of the 600 px from `y` is without a row.
    fn covers(node: &layout::Node, y: f32) -> bool {
        let mut reached = y;
        for row in node.children() {
            let bounds = row.bounds();
            if bounds.y <= reached + 8.0 {
                reached = reached.max(bounds.y + bounds.height);
            }
        }
        reached + 8.0 >= y + 600.0
    }

    #[test]
    fn only_rows_near_the_visible_part_are_made() {
        let mut list = rows(0..500);
        let mut tree = Tree::new(&list as &dyn Widget<(), cosmic::Theme, ()>);
        list.diff(&mut tree);
        let mut node = lay_out(&mut list, &mut tree);
        let mut y = 0.0;
        while y + 600.0 < node.size().height {
            scroll(&mut list, &mut tree, &mut node, y);
            assert!(covers(&node, y), "a gap at {y}");
            assert!(list.rows.len() < 45, "{} rows at {y}", list.rows.len());
            assert_eq!(list.rows.len(), tree.children.len());
            y += 170.0;
        }
        // All were seen, so the height is that of the real rows.
        let bottom = node.size().height - 600.0;
        scroll(&mut list, &mut tree, &mut node, bottom);
        assert_eq!(
            node.size().height,
            450.0 * 50.0 + 50.0 * 90.0 + 499.0 * 4.0 + 16.0
        );
        // And at once to the top, as with the Home key.
        scroll(&mut list, &mut tree, &mut node, 0.0);
        assert!(covers(&node, 0.0));
        assert_eq!(list.places[0], 0);
    }

    #[test]
    fn a_list_that_became_shorter_shows_its_end() {
        let mut list = rows(0..500);
        let mut tree = Tree::new(&list as &dyn Widget<(), cosmic::Theme, ()>);
        list.diff(&mut tree);
        let mut node = lay_out(&mut list, &mut tree);
        scroll(&mut list, &mut tree, &mut node, 20_000.0);
        let mut list = rows(0..30);
        list.diff(&mut tree);
        let node = lay_out(&mut list, &mut tree);
        assert!(covers(&node, node.size().height - 600.0));
    }

    #[test]
    fn rows_keep_their_state_when_mail_arrives_above() {
        let mut list = rows(0..500);
        let mut tree = Tree::new(&list as &dyn Widget<(), cosmic::Theme, ()>);
        list.diff(&mut tree);
        lay_out(&mut list, &mut tree);
        // Marks the state of message 3, then a new message comes first.
        tree.children[3].state = tree::State::new(7_u8);
        tree.children[3].tag = tree::Tag::of::<u8>();
        let state = tree.state.downcast_ref::<State<usize>>();
        assert_eq!(state.made[3].id, 3);
        let mut list = rows(std::iter::once(900).chain(0..500));
        // Space has no state of its own, so look before it is replaced.
        let before = list.near(state, MARGIN);
        assert!(before.contains(&4));
        list.diff(&mut tree);
        let state = tree.state.downcast_ref::<State<usize>>();
        assert_eq!((state.made[0].id, state.made[4].id), (900, 3));
    }

    #[test]
    fn the_row_with_an_open_menu_stays() {
        let open = Key { id: 2, kind: 0 };
        let mut list = rows(0..500).keep(Some(open));
        let mut tree = Tree::new(&list as &dyn Widget<(), cosmic::Theme, ()>);
        list.diff(&mut tree);
        let mut node = lay_out(&mut list, &mut tree);
        scroll(&mut list, &mut tree, &mut node, 9_000.0);
        assert!(covers(&node, 9_000.0));
        assert_eq!(list.places[0], 2);
        assert!(list.places[1] > 100);
    }

    /// Where the rows are, and how far the list is scrolled; scrolls it
    /// first when told where to.
    #[derive(Default)]
    struct Look {
        jump: Option<f32>,
        scrolled: f32,
        rows: Vec<Rectangle>,
    }

    impl Operation for Look {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
            operate(self);
        }

        fn container(&mut self, id: Option<&cosmic::widget::Id>, bounds: Rectangle) {
            if id.is_some() {
                self.rows.push(bounds);
            }
        }

        fn scrollable(
            &mut self,
            _id: Option<&cosmic::widget::Id>,
            _bounds: Rectangle,
            _content: Rectangle,
            translation: Vector,
            state: &mut dyn cosmic::iced::advanced::widget::operation::Scrollable,
        ) {
            self.scrolled = translation.y;
            if let Some(y) = self.jump.take() {
                state.scroll_to(cosmic::iced::widget::scrollable::AbsoluteOffset {
                    x: None,
                    y: Some(y),
                });
            }
        }
    }

    /// The list as the app shows it, in the toolkit's own scrollable:
    /// whatever is scrolled and wherever to, no frame has a gap.
    #[test]
    fn no_frame_has_a_gap_however_it_is_scrolled() {
        use cosmic::iced::runtime::user_interface::{Cache, UserInterface};
        const SIZE: Size = Size::new(300.0, 600.0);
        let view = |ids: Vec<usize>| -> Element<'static, (), cosmic::Theme, ()> {
            let keys = ids.iter().map(|&id| Key { id, kind: 0 }).collect();
            cosmic::iced::widget::scrollable(
                LazyRows::new(keys, move |i| {
                    let id = ids[i];
                    cosmic::iced::widget::container(Space::new().height(if id % 10 == 9 {
                        90.0
                    } else {
                        50.0
                    }))
                    .id(cosmic::widget::Id::new(format!("row {id}")))
                    .into()
                })
                .spacing(4.0_f32)
                .padding(8.0),
            )
            .height(Length::Fill)
            .into()
        };
        let cursor = mouse::Cursor::Available(Point::new(150.0, 300.0));
        let wheel = |y: f32| {
            Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Pixels { x: 0.0, y },
            })
        };
        let mut ui = UserInterface::build(view((0..500).collect()), SIZE, Cache::new(), &mut ());
        let frame = |ui: &mut UserInterface<'_, (), cosmic::Theme, ()>,
                     event: Option<Event>,
                     what: &str| {
            let redraw = Event::Window(cosmic::iced::window::Event::RedrawRequested(
                std::time::Instant::now(),
            ));
            for event in event.into_iter().chain([redraw]) {
                let _ = ui.update(&[event], cursor, &mut (), &mut clipboard::Null, &mut vec![]);
            }
            let mut look = Look::default();
            ui.operate(&(), &mut look);
            let mut reached = look.scrolled;
            for row in &look.rows {
                if row.y <= reached + 8.0 {
                    reached = reached.max(row.y + row.height);
                }
            }
            assert!(
                reached + 8.0 >= look.scrolled + SIZE.height,
                "{what}: rows end at {reached}, scrolled to {}",
                look.scrolled
            );
            assert!(look.rows.len() < 50, "{what}: {} rows", look.rows.len());
            look.scrolled
        };

        assert_eq!(frame(&mut ui, None, "at first"), 0.0);
        let mut at: f32 = 0.0;
        for turn in 0..300 {
            at = frame(&mut ui, Some(wheel(-120.0)), &format!("turn {turn} down"));
        }
        assert!(at > 20_000.0, "only reached {at}");
        for turn in 0..300 {
            at = frame(&mut ui, Some(wheel(1_500.0)), &format!("turn {turn} up"));
        }
        assert_eq!(at, 0.0);
        for to in [20_000.0, 99_999.0, 3_000.0, 12_345.0, 0.0, 99_999.0] {
            let mut jump = Look {
                jump: Some(to),
                ..Look::default()
            };
            ui.operate(&(), &mut jump);
            frame(&mut ui, None, &format!("jumped to {to}"));
        }
        // New mail, then a search with few results, while at the end.
        ui = UserInterface::build(
            view(std::iter::once(900).chain(0..500).collect()),
            SIZE,
            ui.into_cache(),
            &mut (),
        );
        frame(&mut ui, None, "new mail");
        ui = UserInterface::build(view((0..20).collect()), SIZE, ui.into_cache(), &mut ());
        frame(&mut ui, None, "a shorter list");
    }
}
