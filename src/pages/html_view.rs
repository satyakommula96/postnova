// SPDX-License-Identifier: GPL-3.0-only

//! Shows an email rendered by `mail-render` as a "sheet of paper", with a
//! banner for blocked remote images and a switch to the simple view.

use cosmic::iced::{Alignment, Event, Length, Rectangle, Size, advanced};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::models::MessageId;

use crate::app::Message;
use crate::fl;

pub enum PageState {
    Rendering(mail_render::Options),
    Ready(ReadyPage),
    Failed(String),
}

/// Room around an email, in its own background colour: emails that set
/// their margin to 0 would otherwise have their text at the very edge.
pub const PAPER_PADDING: f32 = 12.0;

pub struct ReadyPage {
    /// The colour the page is painted on, for the room around it.
    pub background: cosmic::iced::Color,
    pub options: mail_render::Options,
    /// Layout width in CSS pixels, for finding links under the pointer.
    pub css_width: f32,
    /// The render this page came from, for painting more of its strips.
    pub generation: u64,
    /// Logical (CSS) size of the whole page.
    pub width: f32,
    pub height: f32,
    /// The page's strips from the top. Only those near the part being
    /// read are painted: whole, a long email took hundreds of megabytes.
    pub tiles: Vec<Tile>,
    /// Logical width of strips without wide content (the pane's width when
    /// rendered).
    pub narrow_width: f32,
    /// The part on screen, once the reader has told.
    pub seen: Option<Seen>,
    /// Strips asked for and not here yet.
    pub painting: Vec<usize>,
    /// The renderer let the page go: it is to be rendered again, and is
    /// shown as it is meanwhile.
    pub again: Again,
    pub blocked: usize,
    /// Sites whose tracking pixels were never loaded.
    pub trackers: Vec<String>,
    pub truncated: bool,
    /// Scale the strips were painted at.
    scale: f32,
}

/// Whether a page is rendered again while it shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Again {
    #[default]
    No,
    Wanted,
    UnderWay,
}

/// The part of a page on screen: logical pixels from the page's top, at
/// 100%. Above or below a page off screen, its very top or end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seen {
    pub top: f32,
    pub bottom: f32,
    /// How much fits on screen.
    pub screen: f32,
}

/// Strips are painted when within this many screens of the part being
/// read, and let go of beyond the other.
const PAINT_WITHIN: f32 = 1.5;
const KEEP_WITHIN: f32 = 3.0;

/// Images at or over this size reach the GPU in the background, and are
/// not drawn until then (iced's `MAX_SYNC_SIZE` is 2 MiB): a strip shown
/// as one image would vanish for a frame each time the selection repaints
/// it. Strips are shown in pieces below it instead.
const PIECE_BYTES: usize = 3 * 512 * 1024;

/// Rows of a painted strip shown as one image.
pub struct Piece {
    pub handle: widget::image::Handle,
    /// First row in the strip, and how many (physical pixels).
    pub top: u32,
    pub rows: u32,
}

/// A strip of a page, in logical pixels.
pub struct Tile {
    /// Its pixels; empty when it is not painted.
    pub pieces: Vec<Piece>,
    /// The selection changed while it was being painted: to paint again.
    outdated: bool,
    /// Physical width of the strip's pixels.
    pub pixel_width: u32,
    pub width: f32,
    pub height: f32,
    /// Holds content wider than the pane: it scrolls sideways on its own.
    pub wide: bool,
}

impl ReadyPage {
    pub fn new(page: mail_render::Page) -> Self {
        // Shown at the screen's scale, one painted pixel per screen pixel: a
        // very tall page painted at a lower scale (to save memory) shows a
        // little smaller but sharp, rather than stretched and blurred.
        let scale = page.options.scale.max(0.5);
        let [r, g, b] = page.background;
        let background = cosmic::iced::Color::from_rgb8(r, g, b);
        let mut ready = Self {
            background,
            css_width: page.width as f32 / page.scale.max(0.5),
            options: page.options,
            generation: page.generation,
            width: page.width as f32 / scale,
            height: page.height as f32 / scale,
            tiles: page
                .places
                .iter()
                .map(|place| Tile {
                    pieces: Vec::new(),
                    outdated: false,
                    pixel_width: place.width,
                    width: place.width as f32 / scale,
                    height: place.height as f32 / scale,
                    wide: place.wide,
                })
                .collect(),
            narrow_width: page
                .places
                .iter()
                .find(|t| !t.wide)
                .map_or(page.width, |t| t.width) as f32
                / scale,
            seen: None,
            painting: Vec::new(),
            again: Again::No,
            blocked: page.blocked,
            trackers: page.trackers.clone(),
            truncated: page.truncated,
            scale,
        };
        for (index, strip) in page.tiles.into_iter().enumerate() {
            ready.add_strip(index, strip);
        }
        ready
    }

    pub fn add_strips(&mut self, strips: mail_render::Strips) {
        for (index, strip) in strips.tiles {
            self.add_strip(index, strip);
        }
    }

    fn add_strip(&mut self, index: usize, strip: mail_render::Strip) {
        let Some(tile) = self.tiles.get_mut(index) else {
            return;
        };
        // The renderer keeps no copy, so the pixels move without one.
        let pixels = std::sync::Arc::try_unwrap(strip.pixels).unwrap_or_else(|p| (*p).clone());
        tile.pieces = pieces(strip.width, strip.height, pixels);
    }

    /// The strips painted here or about to be: those to repaint when the
    /// selection changes.
    pub fn painted(&self) -> Vec<usize> {
        (0..self.tiles.len())
            .filter(|i| !self.tiles[*i].pieces.is_empty() || self.painting.contains(i))
            .collect()
    }

    /// How far each strip is from the part on screen, in screens.
    fn distances(&self) -> Vec<f32> {
        let Some(seen) = self.seen else {
            return Vec::new();
        };
        let mut top = 0.0;
        self.tiles
            .iter()
            .map(|tile| {
                let (start, end) = (top, top + tile.height);
                top = end;
                (start - seen.bottom).max(seen.top - end).max(0.0) / seen.screen.max(1.0)
            })
            .collect()
    }

    /// The strips to paint next, those on screen first. None while some
    /// are on their way.
    pub fn to_paint(&self) -> Vec<usize> {
        if !self.painting.is_empty() || self.again != Again::No {
            return Vec::new();
        }
        let distances = self.distances();
        let mut wanted: Vec<usize> = (0..distances.len())
            .filter(|&i| distances[i] <= PAINT_WITHIN)
            .filter(|&i| self.tiles[i].pieces.is_empty() || self.tiles[i].outdated)
            .collect();
        wanted.sort_by(|a, b| distances[*a].total_cmp(&distances[*b]));
        wanted.truncate(mail_render::STRIPS_PER_JOB);
        wanted
    }

    /// `strips` are being painted from now on.
    pub fn start_painting(&mut self, strips: &[usize]) {
        for &i in strips {
            self.tiles[i].outdated = false;
        }
        self.painting = strips.to_vec();
    }

    /// The part on screen changed: lets go of strips now far from it.
    pub fn look_at(&mut self, seen: Seen) {
        self.seen = Some(seen);
        for (i, distance) in self.distances().into_iter().enumerate() {
            if distance > KEEP_WITHIN {
                self.tiles[i].pieces = Vec::new();
            }
        }
    }

    /// Not shown any more, but may be again: keeps its first screens.
    pub fn leave(&mut self) {
        if let Some(seen) = self.seen {
            self.look_at(Seen {
                top: 0.0,
                bottom: seen.screen,
                ..seen
            });
        }
        self.seen = None;
    }

    /// Puts repainted rows (the text selection changed) into the strips.
    /// Only the pieces those rows touch become new images.
    pub fn apply_patches(&mut self, patches: Vec<mail_render::Patch>) {
        for patch in patches {
            let Some(tile) = self.tiles.get_mut(patch.strip) else {
                continue;
            };
            // It may have been painted before the selection changed.
            if self.painting.contains(&patch.strip) {
                tile.outdated = true;
            }
            let width = tile.pixel_width;
            let row_bytes = width as usize * 4;
            let height: u32 = tile.pieces.iter().map(|p| p.rows).sum();
            if width != patch.width
                || patch.top + patch.height > height
                || patch.pixels.len() != patch.height as usize * row_bytes
            {
                continue;
            }
            let (start, end) = (patch.top, patch.top + patch.height);
            for piece in &mut tile.pieces {
                let (top, bottom) = (piece.top, piece.top + piece.rows);
                if bottom <= start || top >= end {
                    continue;
                }
                let widget::image::Handle::Rgba { pixels, .. } = &piece.handle else {
                    continue;
                };
                let mut copy = pixels.to_vec();
                let (from, to) = (start.max(top), end.min(bottom));
                let dst = (from - top) as usize * row_bytes;
                let src = (from - start) as usize * row_bytes;
                let len = (to - from) as usize * row_bytes;
                copy[dst..dst + len].copy_from_slice(&patch.pixels[src..src + len]);
                piece.handle = widget::image::Handle::from_rgba(width, piece.rows, copy);
            }
        }
    }
}

/// A strip's pixels (`width` × `height` RGBA) as images small enough to
/// reach the GPU at once.
fn pieces(width: u32, height: u32, pixels: Vec<u8>) -> Vec<Piece> {
    let row_bytes = (width as usize * 4).max(1);
    let rows_per_piece = (PIECE_BYTES / row_bytes).max(1) as u32;
    if height <= rows_per_piece {
        return vec![Piece {
            handle: widget::image::Handle::from_rgba(width, height, pixels),
            top: 0,
            rows: height,
        }];
    }
    let mut out = Vec::with_capacity(height.div_ceil(rows_per_piece) as usize);
    let mut top = 0;
    while top < height {
        let rows = rows_per_piece.min(height - top);
        let start = top as usize * row_bytes;
        let bytes = pixels[start..start + rows as usize * row_bytes].to_vec();
        out.push(Piece {
            handle: widget::image::Handle::from_rgba(width, rows, bytes),
            top,
            rows,
        });
        top += rows;
    }
    out
}

impl ReadyPage {
    /// Width the whole page (its widest strip) is shown at: its own width
    /// (100%, wide stretches scrolling sideways), or narrower when fitted
    /// to the pane.
    pub fn display_width(&self, available: f32, fit_width: bool) -> f32 {
        if fit_width {
            self.width.min(available.max(200.0))
        } else {
            self.width
        }
    }

    /// Width of the sheet in the reader: at 100% only wide stretches go
    /// past the pane's width, and they scroll inside it.
    fn sheet_width(&self, available: f32, fit_width: bool) -> f32 {
        if fit_width {
            self.display_width(available, true)
        } else {
            self.narrow_width
                .min(self.width)
                .max(self.width.min(available.max(200.0)))
        }
    }

    /// Wider than the pane, so fit/actual size matters.
    pub fn is_wide(&self, available: f32) -> bool {
        self.width > available.max(200.0) + 1.0
    }
}

/// How a rendered message is shown.
#[derive(Clone, Copy)]
pub struct Shown {
    /// Fitted to the pane width instead of at 100%.
    pub fit_width: bool,
    /// The pointer is on one of its links.
    pub on_link: bool,
    /// Trusting the sender with images is offered: it would load them.
    pub offer_trust: bool,
}

pub fn view<'a>(
    id: MessageId,
    state: &'a PageState,
    remote_allowed: bool,
    available: f32,
    sender: &'a str,
    shown: Shown,
    extra_tools: Vec<Element<'a, Message>>,
) -> Element<'a, Message> {
    let Shown {
        fit_width,
        on_link,
        offer_trust,
    } = shown;
    let spacing = cosmic::theme::spacing();
    match state {
        PageState::Rendering(_) => widget::text::body(fl!("rendering")).into(),
        PageState::Failed(e) => widget::warning(fl!("render-failed", error = e.as_str())).into(),
        PageState::Ready(page) => {
            let mut column = widget::column::with_capacity(4).spacing(spacing.space_xs);
            // Privacy banner: choices wrap onto new lines instead of squashing.
            if page.blocked > 0 && !remote_allowed {
                let sender = sender.trim().to_lowercase();
                let domain = sender
                    .rsplit_once('@')
                    .map(|(_, d)| d.to_owned())
                    .unwrap_or_default();
                let choice = |label: String, msg: Message| -> Element<'a, Message> {
                    widget::button::custom(
                        widget::text::body(label)
                            .wrapping(cosmic::iced::widget::text::Wrapping::None),
                    )
                    .class(cosmic::theme::Button::Text)
                    .padding([spacing.space_xxs, spacing.space_xs])
                    .on_press(msg)
                    .into()
                };
                let mut choices: Vec<Element<'a, Message>> = vec![
                    widget::button::standard(fl!("load-images"))
                        .on_press(Message::LoadImages(id))
                        .into(),
                ];
                if offer_trust && !sender.is_empty() {
                    choices.push(choice(
                        fl!("always-from", who = sender.clone()),
                        Message::TrustImages(sender.clone(), false),
                    ));
                }
                if offer_trust && !domain.is_empty() {
                    choices.push(choice(
                        fl!("always-from", who = format!("@{domain}")),
                        Message::TrustImages(domain, true),
                    ));
                }
                let banner = widget::column::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .push(
                        widget::row::with_capacity(2)
                            .spacing(spacing.space_xs)
                            .align_y(Alignment::Center)
                            .push(icon::from_name("security-high-symbolic").size(16))
                            .push(widget::text::body(fl!(
                                "remote-blocked",
                                count = page.blocked
                            ))),
                    )
                    .push(
                        widget::flex_row(choices)
                            .row_spacing(spacing.space_xxs)
                            .column_spacing(spacing.space_xs),
                    );
                let banner = if page.trackers.is_empty() {
                    banner
                } else {
                    banner.push(widget::text::caption(fl!(
                        "trackers-blocked",
                        sites = page.trackers.join(", ")
                    )))
                };
                column = column.push(
                    widget::container(banner)
                        .padding(spacing.space_s)
                        .width(Length::Fill)
                        .class(cosmic::theme::Container::Secondary),
                );
            } else if !page.trackers.is_empty() {
                // Images shown (or there were no others): say what still
                // was not loaded, and why.
                column = column.push(
                    widget::container(
                        widget::row::with_capacity(2)
                            .spacing(spacing.space_xs)
                            .align_y(Alignment::Center)
                            .push(icon::from_name("security-high-symbolic").size(16))
                            .push(widget::text::caption(fl!(
                                "trackers-blocked",
                                sites = page.trackers.join(", ")
                            ))),
                    )
                    .padding([spacing.space_xxs, spacing.space_s])
                    .width(Length::Fill),
                );
            }
            let mut tools: Vec<Element<'a, Message>> = Vec::with_capacity(4);
            if page.is_wide(available) {
                tools.push(if fit_width {
                    tool(
                        "zoom-original-symbolic",
                        fl!("actual-size"),
                        Message::ToggleActualSize(id),
                    )
                } else {
                    tool(
                        "zoom-fit-best-symbolic",
                        fl!("fit-width"),
                        Message::ToggleActualSize(id),
                    )
                });
            }
            tools.push(tool(
                "text-x-generic-symbolic",
                fl!("simple-view"),
                Message::ToggleSimpleView(id),
            ));
            tools.push(tool(
                "web-browser-symbolic",
                fl!("open-in-browser"),
                Message::OpenInBrowser(id),
            ));
            tools.extend(extra_tools);
            column = column.push(toolbar(tools));

            // 100%: the page as painted; stretches wider than the pane
            // (wide tables) scroll sideways on their own. Fitted: the whole
            // page is scaled down to the pane.
            let fitted = fit_width && page.is_wide(available);
            let factor = if fitted {
                page.display_width(available, true) / page.width
            } else {
                1.0
            };
            let sheet_width = page.sheet_width(available, fitted);
            // At 100%, pixels are drawn as painted: smoothing would blur the
            // whole page when the sheet sits at a fractional position.
            // Scaled down to fit (or painted below the screen's scale), it
            // is smoothed.
            let filter = if (factor - 1.0).abs() < 0.001 {
                cosmic::iced::widget::image::FilterMethod::Nearest
            } else {
                cosmic::iced::widget::image::FilterMethod::Linear
            };
            // Runs of strips that scroll together (or not at all). Each
            // reports the pointer from the page's top-left, scrolled
            // sideways or not, for finding links and selecting.
            let mut sheet = widget::column::with_capacity(page.tiles.len() + 1)
                .width(Length::Fixed(sheet_width))
                .push(Watch {
                    seen: page.seen,
                    height: page.height,
                    factor,
                    tell: Box::new(move |seen| Message::PageSeen(id, seen)),
                });
            let mut top = 0.0;
            let mut tiles = page.tiles.iter().peekable();
            while let Some(first) = tiles.next() {
                let wide = first.wide && !fitted;
                let mut run = vec![first];
                while let Some(next) = tiles.next_if(|t| t.wide == first.wide) {
                    run.push(next);
                }
                let mut strips = widget::column::with_capacity(run.len());
                let mut height = 0.0;
                for tile in run {
                    // Holds its place, so nothing moves when it is painted.
                    if tile.pieces.is_empty() {
                        strips = strips.push(
                            widget::Space::new()
                                .width(Length::Fixed(tile.width * factor))
                                .height(Length::Fixed(tile.height * factor)),
                        );
                    }
                    for piece in &tile.pieces {
                        strips = strips.push(
                            widget::image(piece.handle.clone())
                                .width(Length::Fixed(tile.width * factor))
                                .height(Length::Fixed(piece.rows as f32 / page.scale * factor))
                                .content_fit(cosmic::iced::ContentFit::Fill)
                                .filter_method(filter),
                        );
                    }
                    height += tile.height * factor;
                }
                let offset = top;
                // Clicks are handled here, not around the whole sheet: a
                // mouse area takes every left press and release over it,
                // so an outer one would never see them.
                let tracked = cosmic::iced::widget::mouse_area(strips)
                    .on_move(move |p| {
                        Message::PageHover(id, cosmic::iced::Point::new(p.x, p.y + offset))
                    })
                    .on_press(Message::PageClick(id))
                    .on_release(Message::PageRelease(id))
                    .on_right_press(Message::PageRightClick(id));
                sheet = sheet.push(if wide {
                    Element::from(widget::scrollable::horizontal(tracked).width(Length::Fill))
                } else {
                    Element::from(tracked)
                });
                top += height;
            }
            // Leaving the whole sheet (not just one stretch of it) ends a
            // press or drag.
            let clickable = cosmic::iced::widget::mouse_area(sheet)
                .on_exit(Message::PageLeave(id))
                // A hand over links, as in a browser; text elsewhere.
                .interaction(if on_link {
                    cosmic::iced::mouse::Interaction::Pointer
                } else {
                    cosmic::iced::mouse::Interaction::Text
                });
            let paper_color = page.background;
            let paper = widget::container(clickable)
                .class(cosmic::theme::Container::custom(move |_| {
                    cosmic::iced::widget::container::Style {
                        background: Some(paper_color.into()),
                        border: cosmic::iced::Border {
                            radius: 8.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }
                }))
                // The whole width, so the page's colour reaches the card's
                // edge on the right too (the page is painted in steps of
                // 16 px, and leaves room for the scrollbar).
                .width(Length::Fill)
                .padding(PAPER_PADDING);
            column = column.push(paper);
            if page.truncated {
                column = column.push(widget::text::caption(fl!("page-truncated")));
            }
            column.into()
        }
    }
}

/// Sits at the top of a page, unseen, and tells which part of the page is
/// on screen when that changed.
struct Watch<'a> {
    /// What it told last.
    seen: Option<Seen>,
    /// The page's height at 100%, and the scale it is shown at.
    height: f32,
    factor: f32,
    tell: Box<dyn Fn(Seen) -> Message + 'a>,
}

impl Watch<'_> {
    /// `top`: the page's top, from the top of the screen's part of it.
    fn look(&self, top: f32, screen: f32) -> Option<Seen> {
        let screen = screen / self.factor.max(0.01);
        let from = top / self.factor.max(0.01);
        let now = Seen {
            top: from.clamp(0.0, self.height),
            bottom: (from + screen).clamp(0.0, self.height),
            screen,
        };
        // Not for every line scrolled: strips are painted well ahead.
        let moved = self.seen.is_none_or(|old| {
            let step = screen / 4.0;
            (old.top - now.top).abs() > step
                || (old.bottom - now.bottom).abs() > step
                || (old.screen - now.screen).abs() > step
        });
        (moved && screen > 0.0).then_some(now)
    }
}

impl advanced::Widget<Message, cosmic::Theme, cosmic::Renderer> for Watch<'_> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Shrink, Length::Shrink)
    }

    fn layout(
        &mut self,
        _: &mut advanced::widget::Tree,
        _: &cosmic::Renderer,
        _: &advanced::layout::Limits,
    ) -> advanced::layout::Node {
        advanced::layout::Node::new(Size::ZERO)
    }

    fn update(
        &mut self,
        _: &mut advanced::widget::Tree,
        _: &Event,
        layout: advanced::Layout<'_>,
        _: cosmic::iced::mouse::Cursor,
        _: &cosmic::Renderer,
        _: &mut dyn advanced::Clipboard,
        shell: &mut advanced::Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if let Some(seen) = self.look(viewport.y - layout.bounds().y, viewport.height) {
            self.seen = Some(seen);
            shell.publish((self.tell)(seen));
        }
    }

    fn draw(
        &self,
        _: &advanced::widget::Tree,
        _: &mut cosmic::Renderer,
        _: &cosmic::Theme,
        _: &advanced::renderer::Style,
        _: advanced::Layout<'_>,
        _: cosmic::iced::mouse::Cursor,
        _: &Rectangle,
    ) {
    }
}

impl<'a> From<Watch<'a>> for Element<'a, Message> {
    fn from(watch: Watch<'a>) -> Self {
        Self::new(watch)
    }
}

/// A small icon button with a tooltip, for the row above a message body.
pub fn tool<'a>(icon_name: &'static str, label: String, message: Message) -> Element<'a, Message> {
    widget::tooltip(
        widget::button::icon(icon::from_name(icon_name))
            .extra_small()
            .on_press(message),
        widget::text::caption(label),
        widget::tooltip::Position::Bottom,
    )
    .into()
}

/// The right-aligned row of [`tool`] buttons above a message body.
pub fn toolbar<'a>(tools: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    let mut row = widget::row::with_capacity(tools.len() + 1)
        .spacing(cosmic::theme::spacing().space_xxxs)
        .align_y(Alignment::Center)
        .push(widget::space::horizontal());
    for t in tools {
        row = row.push(t);
    }
    row.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page of one `width` × `height` strip, each row filled with its
    /// row number.
    fn page(width: u32, height: u32) -> ReadyPage {
        let pixels: Vec<u8> = (0..height)
            .flat_map(|y| std::iter::repeat_n((y % 251) as u8, width as usize * 4))
            .collect();
        ReadyPage::new(mail_render::Page {
            key: 1,
            generation: 1,
            options: mail_render::Options {
                width,
                scale: 1.0,
                allow_remote: false,
                dark: false,
            },
            width,
            height,
            scale: 1.0,
            places: vec![mail_render::Place {
                width,
                height,
                wide: false,
            }],
            tiles: vec![mail_render::Strip {
                pixels: std::sync::Arc::new(pixels),
                width,
                height,
                wide: false,
            }],
            blocked: 0,
            trackers: Vec::new(),
            truncated: false,
            background: [255, 255, 255],
        })
    }

    fn row(page: &ReadyPage, y: u32) -> u8 {
        let piece = page.tiles[0]
            .pieces
            .iter()
            .find(|p| p.top <= y && y < p.top + p.rows)
            .unwrap();
        let widget::image::Handle::Rgba { pixels, width, .. } = &piece.handle else {
            panic!("not pixels");
        };
        pixels[((y - piece.top) * width * 4) as usize]
    }

    #[test]
    fn strips_are_shown_in_pieces_small_enough_to_draw_at_once() {
        let page = page(1400, 4096);
        let pieces = &page.tiles[0].pieces;
        assert!(pieces.len() > 1);
        assert!(
            pieces
                .iter()
                .all(|p| p.rows as usize * 1400 * 4 <= PIECE_BYTES)
        );
        assert_eq!(pieces.iter().map(|p| p.rows).sum::<u32>(), 4096);
        assert_eq!(
            (row(&page, 0), row(&page, 300), row(&page, 4095)),
            (0, 49, 79)
        );
    }

    /// A page of ten strips of 1000 rows, the first two painted.
    fn long_page() -> ReadyPage {
        let strip = mail_render::Strip {
            pixels: std::sync::Arc::new(vec![9; 100 * 1000 * 4]),
            width: 100,
            height: 1000,
            wide: false,
        };
        let mut page = page(100, 1);
        page.height = 10_000.0;
        page.tiles = (0..10)
            .map(|_| Tile {
                pieces: Vec::new(),
                outdated: false,
                pixel_width: 100,
                width: 100.0,
                height: 1000.0,
                wide: false,
            })
            .collect();
        page.add_strip(0, strip.clone());
        page.add_strip(1, strip);
        page
    }

    fn seen(top: f32) -> Seen {
        Seen {
            top,
            bottom: (top + 500.0).min(10_000.0),
            screen: 500.0,
        }
    }

    /// Paints until nothing more is wanted.
    fn paint(page: &mut ReadyPage) {
        loop {
            let strips = page.to_paint();
            if strips.is_empty() {
                return;
            }
            page.start_painting(&strips);
            assert!(page.to_paint().is_empty(), "one request at a time");
            page.painting.clear();
            page.add_strips(mail_render::Strips {
                tiles: strips
                    .into_iter()
                    .map(|i| {
                        let strip = mail_render::Strip {
                            pixels: std::sync::Arc::new(vec![9; 100 * 1000 * 4]),
                            width: 100,
                            height: 1000,
                            wide: false,
                        };
                        (i, strip)
                    })
                    .collect(),
            });
        }
    }

    #[test]
    fn strips_are_painted_near_what_is_read_and_dropped_far_from_it() {
        let mut page = long_page();
        assert!(page.to_paint().is_empty(), "not before it is on screen");
        page.look_at(seen(0.0));
        paint(&mut page);
        assert_eq!(page.painted(), [0, 1]);
        // Dragged to the middle: what is on screen first.
        page.look_at(seen(5200.0));
        assert_eq!(page.to_paint()[0], 5);
        paint(&mut page);
        assert_eq!(page.painted(), [4, 5, 6], "the start was dropped");
        // A little further: kept for going back.
        page.look_at(seen(6400.0));
        paint(&mut page);
        assert_eq!(page.painted(), [4, 5, 6, 7]);
        page.look_at(seen(9500.0));
        paint(&mut page);
        assert_eq!(page.painted(), [7, 8, 9]);
        // Another message is opened: only the first screens stay.
        page.look_at(seen(0.0));
        paint(&mut page);
        page.look_at(seen(1900.0));
        paint(&mut page);
        page.leave();
        assert_eq!(page.painted(), [0, 1, 2]);
        assert!(page.seen.is_none());
    }

    #[test]
    fn a_strip_painted_while_the_selection_changed_is_painted_again() {
        let mut page = long_page();
        page.look_at(seen(2100.0));
        let strips = page.to_paint();
        assert_eq!(strips, [2, 3]);
        page.start_painting(&strips);
        assert_eq!(page.painted(), [0, 1, 2, 3], "patches are asked for these");
        page.apply_patches(vec![mail_render::Patch {
            strip: 2,
            top: 0,
            width: 100,
            height: 1,
            pixels: vec![7; 400],
        }]);
        page.painting.clear();
        assert_eq!(page.to_paint(), [2, 3]);
        paint(&mut page);
        assert!(page.to_paint().is_empty());
    }

    /// A long email as the reader shows it: scrolled anywhere, its own
    /// content is on screen, and only a little of it in memory.
    #[tokio::test]
    async fn a_long_email_shows_wherever_it_is_scrolled_to() {
        use cosmic::iced::advanced::{clipboard, mouse, renderer::Headless};
        use cosmic::iced::runtime::user_interface::{Cache, UserInterface};
        const SCREEN: Size = Size::new(500.0, 600.0);
        // Bands of 500 px, each in a colour of its own.
        let bands: String = (0..100)
            .map(|i| format!(r#"<div style="height:500px;background:rgb({i},200,50)"></div>"#))
            .collect();
        let options = mail_render::Options {
            width: 400,
            scale: 1.0,
            allow_remote: false,
            dark: false,
        };
        let renderer = mail_render::Renderer::new();
        let html = format!(r#"<body style="margin:0">{bands}</body>"#);
        let page = renderer.render(1, html, options).await.unwrap();
        assert!(page.height >= 50_000);
        let generation = page.generation;
        let mut state = PageState::Ready(ReadyPage::new(page));
        let mut screen = <cosmic::Renderer as Headless>::new(
            cosmic::iced::Font::DEFAULT,
            14.0.into(),
            Some("tiny-skia"),
        )
        .await
        .expect("a renderer without a window");
        let mut cache = Cache::new();
        let cursor = mouse::Cursor::Available(cosmic::iced::Point::new(200.0, 300.0));
        let wheel = |y: f32| {
            Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Pixels { x: 0.0, y },
            })
        };
        let mut shown = Vec::new();
        for by in [0.0, -900.0, -20_000.0, -90_000.0, 30_000.0, 90_000.0] {
            let mut event = Some(wheel(by));
            // Frames until nothing more is asked for.
            for _ in 0..20 {
                let shape = Shown {
                    fit_width: false,
                    on_link: false,
                    offer_trust: false,
                };
                let body = view(1, &state, false, 450.0, "", shape, Vec::new());
                let mut ui = UserInterface::build(
                    widget::scrollable(body).height(Length::Fill),
                    SCREEN,
                    cache,
                    &mut screen,
                );
                let redraw = Event::Window(cosmic::iced::window::Event::RedrawRequested(
                    std::time::Instant::now(),
                ));
                let mut messages = Vec::new();
                for event in event.take().into_iter().chain([redraw]) {
                    let _ = ui.update(
                        &[event],
                        cursor,
                        &mut screen,
                        &mut clipboard::Null,
                        &mut messages,
                    );
                }
                let theme = cosmic::theme::Theme::light();
                let style = advanced::renderer::Style {
                    icon_color: cosmic::iced::Color::BLACK,
                    text_color: cosmic::iced::Color::BLACK,
                    scale_factor: 1.0,
                };
                ui.draw(&mut screen, &theme, &style, cursor);
                cache = ui.into_cache();
                let PageState::Ready(page) = &mut state else {
                    unreachable!()
                };
                for message in messages {
                    if let Message::PageSeen(1, seen) = message {
                        page.look_at(seen);
                    }
                }
                let strips = page.to_paint();
                if strips.is_empty() {
                    break;
                }
                page.start_painting(&strips);
                let strips = renderer.paint(1, generation, strips).await.unwrap();
                page.painting.clear();
                page.add_strips(strips);
            }
            let pixels = screen.screenshot(Size::new(500, 600), 1.0, cosmic::iced::Color::WHITE);
            let at = (500 * 300 + 200) * 4;
            let [red, green, blue] = [pixels[at], pixels[at + 1], pixels[at + 2]];
            assert_eq!((green, blue), (200, 50), "scrolled by {by}: not painted");
            shown.push(red);
            let PageState::Ready(page) = &state else {
                unreachable!()
            };
            let painted = page.painted().len();
            assert!(painted <= 4, "{painted} strips of {}", page.tiles.len());
        }
        assert_eq!(shown[0], 0, "{shown:?}");
        assert!(shown[1] >= 2, "{shown:?}");
        assert!(shown[2] > 35, "{shown:?}");
        assert_eq!(shown[3], 99, "{shown:?}");
        assert!((30..50).contains(&shown[4]), "{shown:?}");
        assert_eq!(shown[5], 0, "{shown:?}");
    }

    #[test]
    fn a_page_tells_where_it_is_on_screen() {
        let watch = |seen| Watch {
            seen,
            height: 10_000.0,
            factor: 0.5,
            tell: Box::new(|_| Message::Done(Ok(()))),
        };
        // Shown at half size, a screen of 400 px fits 800 of the page's.
        let first = watch(None).look(-100.0, 400.0).unwrap();
        assert_eq!((first.top, first.bottom), (0.0, 600.0));
        assert!(watch(Some(first)).look(-60.0, 400.0).is_none(), "a bit");
        let on = watch(Some(first)).look(2000.0, 400.0).unwrap();
        assert_eq!((on.top, on.bottom, on.screen), (4000.0, 4800.0, 800.0));
        // Far above the screen: its end.
        let past = watch(Some(on)).look(90_000.0, 400.0).unwrap();
        assert_eq!((past.top, past.bottom), (10_000.0, 10_000.0));
        assert!(watch(Some(past)).look(95_000.0, 400.0).is_none());
    }

    #[test]
    fn a_selection_patch_across_pieces_lands_in_both() {
        let mut page = page(1400, 4096);
        let boundary = page.tiles[0].pieces[1].top;
        let untouched = page.tiles[0].pieces[3].handle.id();
        let (top, height) = (boundary - 2, 4);
        page.apply_patches(vec![mail_render::Patch {
            strip: 0,
            top,
            width: 1400,
            height,
            pixels: vec![250; (height * 1400 * 4) as usize],
        }]);
        for y in top..top + height {
            assert_eq!(row(&page, y), 250, "row {y}");
        }
        assert_eq!(row(&page, top - 1), ((top - 1) % 251) as u8);
        assert_eq!(row(&page, top + height), ((top + height) % 251) as u8);
        assert_eq!(
            page.tiles[0].pieces[3].handle.id(),
            untouched,
            "others kept"
        );
    }
}
