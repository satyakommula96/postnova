// SPDX-License-Identifier: GPL-3.0-only

//! Building a document from an email, laying it out with the fix-ups of
//! [`crate::tables`] and [`crate::boxes`], and painting it in strips.

use super::*;

/// Blitz's default sheet and ours, parsed once. As user-agent sheets they
/// rank below everything the email says, its old attributes included
/// (`<body leftmargin="0">`), as a browser's own defaults do.
pub(crate) fn base_stylesheets() -> Vec<blitz_dom::UserAgentStylesheet> {
    use blitz_dom::UserAgentStylesheet;
    static SHEET: std::sync::LazyLock<UserAgentStylesheet> =
        std::sync::LazyLock::new(|| UserAgentStylesheet::parse(BASE_STYLE));
    vec![UserAgentStylesheet::default_sheet(), SHEET.clone()]
}

/// Height of the laid-out content (CSS pixels).
pub(crate) fn content_height(doc: &BaseDocument) -> f32 {
    let layout = doc.root_element().final_layout();
    layout.size.height.max(layout.scroll_height())
}

/// The canvas a page is painted on.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Canvas {
    pub(crate) scale: f32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) truncated: bool,
}

impl Canvas {
    /// Paints all of `content` (CSS height) at `css_width`, at `scale` or
    /// lower when the page would use too much memory.
    pub(crate) fn new(css_width: f32, content: f32, scale: f32) -> Self {
        let truncated = content > MAX_HEIGHT;
        let css_height = content.clamp(50.0, MAX_HEIGHT);
        let budget_scale =
            (MAX_PIXEL_BYTES / (f64::from(css_width) * f64::from(css_height) * 4.0)).sqrt() as f32;
        let scale = scale.min(budget_scale).max(0.5);
        Self {
            scale,
            width: (css_width * scale).round() as u32,
            height: (css_height * scale).ceil() as u32,
            truncated,
        }
    }

    pub(crate) fn viewport(&self) -> Viewport {
        Viewport::new(self.width, self.height, self.scale, ColorScheme::Light)
    }
}

/// A document parsed and laid out once, its remote images (if allowed)
/// still downloading.
pub(crate) struct Started {
    pub(crate) doc: BaseDocument,
    pub(crate) loader: Arc<Loader>,
    pub(crate) options: Options,
    /// Whether scroll areas are expanded (see [`fix_up`]).
    pub(crate) expand: bool,
}

impl Started {
    /// Allowed downloads still on their way.
    pub(crate) fn waiting(&self) -> bool {
        self.loader.in_flight.load(Ordering::SeqCst) > 0
    }
}

/// [`start`] and [`finish`] in one go, waiting for downloads here.
pub(crate) fn render(
    html: &str,
    options: Options,
    runtime: &tokio::runtime::Handle,
    expand: bool,
) -> (BaseDocument, Painting, Page) {
    let mut started = start(html, options, runtime, expand);
    let deadline = Instant::now() + REMOTE_WAIT;
    while started.waiting() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(40));
        started.doc.handle_messages();
    }
    finish(started)
}

/// Fonts for a new document. Without one Blitz builds a fresh collection
/// per document and looks the system fonts up again on every email; clones
/// of one collection share that work (as Blitz's own browser does).
pub(crate) fn shared_fonts() -> blitz_dom::FontContext {
    use parley::fontique::{Blob, Collection, CollectionOptions, SourceCache};
    static FONTS: std::sync::OnceLock<blitz_dom::FontContext> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut fonts = blitz_dom::FontContext {
                source_cache: SourceCache::new_shared(),
                collection: Collection::new(CollectionOptions {
                    shared: false,
                    system_fonts: true,
                }),
            };
            fonts
                .collection
                .register_fonts(Blob::new(Arc::new(blitz_dom::BULLET_FONT) as _), None);
            stand_in_fonts(&mut fonts.collection);
            fonts
        })
        .clone()
}

/// Fonts emails ask for that Linux rarely has, each with what a browser
/// gets instead from fontconfig: a font with the same letter widths where
/// there is one, so lines break where the sender saw them, otherwise the
/// usual font of its kind. Blitz looks names up as they are and, finding
/// none, used serif: `'Mulish', Arial` came out in Noto Serif.
const STAND_INS: &[(&str, Option<&str>, parley::fontique::GenericFamily)] = {
    use parley::fontique::GenericFamily::{Monospace, SansSerif, Serif};
    &[
        ("Arial", Some("Liberation Sans"), SansSerif),
        ("Helvetica", Some("Liberation Sans"), SansSerif),
        ("Helvetica Neue", Some("Liberation Sans"), SansSerif),
        ("Calibri", Some("Carlito"), SansSerif),
        ("Verdana", None, SansSerif),
        ("Tahoma", None, SansSerif),
        ("Segoe UI", None, SansSerif),
        ("Trebuchet MS", None, SansSerif),
        ("Lucida Grande", None, SansSerif),
        ("Lucida Sans Unicode", None, SansSerif),
        ("Geneva", None, SansSerif),
        ("Century Gothic", None, SansSerif),
        ("Roboto", None, SansSerif),
        ("Open Sans", None, SansSerif),
        ("Lato", None, SansSerif),
        ("Times New Roman", Some("Liberation Serif"), Serif),
        ("Times", Some("Liberation Serif"), Serif),
        ("Cambria", Some("Caladea"), Serif),
        ("Georgia", None, Serif),
        ("Garamond", None, Serif),
        ("Palatino", None, Serif),
        ("Palatino Linotype", None, Serif),
        ("Book Antiqua", None, Serif),
        ("Courier New", Some("Liberation Mono"), Monospace),
        ("Courier", Some("Liberation Mono"), Monospace),
        ("Consolas", None, Monospace),
        ("Monaco", None, Monospace),
        ("Menlo", None, Monospace),
        ("Lucida Console", None, Monospace),
    ]
};

/// Registers the stand-ins of [`STAND_INS`] under the names asked for,
/// where the system has no font of that name.
fn stand_in_fonts(collection: &mut parley::fontique::Collection) {
    use parley::fontique::{Blob, FamilyId, FontInfoOverride};
    let mut files: std::collections::HashMap<FamilyId, Vec<Blob<u8>>> = Default::default();
    for &(name, twin, kind) in STAND_INS {
        if collection.family_id(name).is_some() {
            continue;
        }
        let Some(family) = twin
            .and_then(|twin| collection.family_id(twin))
            .or_else(|| collection.generic_families(kind).next())
        else {
            continue;
        };
        let blobs = files
            .entry(family)
            .or_insert_with(|| font_files(collection, family));
        for blob in blobs.iter() {
            let rename = FontInfoOverride {
                family_name: Some(name),
                ..Default::default()
            };
            collection.register_fonts(blob.clone(), Some(rename));
        }
    }
}

/// The files of a family's regular and bold fonts, upright and italic, at
/// normal width. Collections (`.ttc`) are skipped: they may hold other
/// families, which would all take the new name.
fn font_files(
    collection: &mut parley::fontique::Collection,
    family: parley::fontique::FamilyId,
) -> Vec<parley::fontique::Blob<u8>> {
    use parley::fontique::{Blob, FontWidth, SourceKind};
    let Some(info) = collection.family(family) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for font in info.fonts() {
        let weight = font.weight().value();
        if font.width() != FontWidth::NORMAL || !(weight == 400.0 || weight == 700.0) {
            continue;
        }
        if let SourceKind::Path(path) = &font.source().kind
            && !paths.contains(path)
        {
            paths.push(path.clone());
        }
    }
    paths
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .filter(|data| !data.starts_with(b"ttcf"))
        .map(|data| Blob::new(Arc::new(data) as _))
        .collect()
}

/// Parses `html` and lays it out; allowed remote images start downloading.
pub(crate) fn start(
    html: &str,
    options: Options,
    runtime: &tokio::runtime::Handle,
    expand: bool,
) -> Started {
    let scale = options.scale.max(0.5);
    let width = options.width.max(200);
    let physical_width = (width as f32 * scale).round() as u32;

    let loader = Arc::new(Loader {
        allow_remote: options.allow_remote,
        runtime: runtime.clone(),
        in_flight: Arc::new(AtomicUsize::new(0)),
        started: AtomicUsize::new(0),
        blocked: AtomicUsize::new(0),
        trackers: crate::trackers::find(html),
    });
    let config = DocumentConfig {
        viewport: Some(Viewport::new(
            physical_width,
            (800.0 * scale) as u32,
            scale,
            ColorScheme::Light,
        )),
        net_provider: Some(loader.clone()),
        // Full layout on every pass: the scroll-area expansion edits styles
        // after the first layout, and incremental relayout can then trip
        // over stale layout-tree state.
        incremental: Some(false),
        font_ctx: Some(shared_fonts()),
        ua_stylesheets: base_stylesheets(),
        ..Default::default()
    };
    // Always parsed as HTML, as mail clients do: Blitz takes a page that
    // starts with an XHTML doctype or `<html xmlns=...>` for XML, and most
    // such email templates are not well-formed XML (an unclosed `<br>`
    // swallows the rest of its block). Anything before them stops that.
    let source = format!(
        "<!---->{}",
        color_emoji(&word_break_opportunities(&sane_lengths(
            &without_remote_styles(html),
        )))
    );
    let mut doc = HtmlDocument::from_html(&source, config).into_inner();

    // Each layout pass costs as much as the first on long emails, so fixes
    // that only read attributes are made before the first one.
    // Percentage cell widths include padding in browsers.
    percent_cells_border_box(&mut doc);
    // `bgcolor="#FFF"` is white, not near black.
    legacy_background_colours(&mut doc);
    // What collapsed `<details>` hold is shown.
    open_details(&mut doc);
    // Long paths and IDs in cells may break anywhere, so they fit.
    break_long_words_in_cells(&mut doc);
    // `<table align="center">` is centred.
    center_aligned_tables(&mut doc);
    doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);

    // Remote style sheets hold back layout until they arrive, so with
    // remote content the fixes wait for [`finish`], made on the layout
    // with what was downloaded.
    if !options.allow_remote {
        fix_up(&mut doc, expand);
    }

    Started {
        doc,
        loader,
        options,
        expand,
    }
}

/// The fixes made to a laid-out document where Blitz's layout differs from
/// a browser's, each followed by a new layout if it changed anything.
fn fix_up(doc: &mut BaseDocument, expand: bool) {
    // The body's colour fills the page, as in a browser.
    if body_colour_fills_the_page(doc) {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Tables set inline-block are laid out as inline tables, as in a
    // browser, before anything measures them.
    let tables = inline_block_tables(doc);
    if !tables.is_empty() {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
        clear_former_row_sizes(doc, &tables);
    }

    // `word-break: break-word` keeps words whole where they fit, as in
    // browsers, so columns are not squeezed to a few letters.
    if break_words_as_browsers(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Cells a mobile layout turns into blocks stack, instead of vanishing.
    if stack_block_cells(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
        forget_former_tables(doc);
    }

    // Cells spanning columns take the width their columns' cells set.
    if spanning_cells_follow_columns(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Fixed-width columns of a wider table share its width.
    if stretch_fixed_columns(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Percentage columns get their share of the table. Fixing them can
    // widen the box around the table: another go, with its new width.
    for _ in 0..3 {
        if percent_columns(doc) == 0 {
            break;
        }
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }
    // A cell's height is the least it may have, not a limit. A
    // cell holding one that grows may overflow only then: another go.
    for _ in 0..4 {
        if cell_heights_as_least(doc) == 0 {
            break;
        }
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Inline flex boxes stop at their container's width, as in a browser.
    if fit_inline_boxes(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Text that may not wrap but runs past the pane or its table's box
    // wraps.
    if wrap_text_running_past_its_box(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Fixed-width tables grow to hold wider tables and images, as in a
    // browser, when the pane has room; insets change as they do, so it may
    // take another go.
    for _ in 0..6 {
        if grow_fixed_tables_to_content(doc) == 0 {
            break;
        }
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Fixed-width tables nested in a card too narrow for them fit it.
    if fit_nested_fixed_tables(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Columns of tables too narrow for their content share the width as
    // in a browser.
    if share_column_widths(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Bullets of right-to-left lists go on the right.
    if rtl_list_markers_inside(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Tables wider than their box only because of the column widths they
    // ask for let those widths give way, so they fit instead of bleeding.
    // Text wraps anew in the narrower columns, so it may take another go.
    for _ in 0..3 {
        if relax_overflowing_columns(doc) == 0 {
            break;
        }
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }
    // Tables whose content needs more room than that let their cells'
    // padding give way too.
    for _ in 0..3 {
        if squeeze_cell_padding(doc) == 0 {
            break;
        }
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Identifiers and paths in tables that still do not fit wrap at their
    // `_`, `.` and `/`, and camelCase names between their parts.
    if break_identifiers_in_overflowing_tables(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
        // That may leave little enough over for the padding to give.
        for _ in 0..3 {
            if squeeze_cell_padding(doc) == 0 {
                break;
            }
            doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
        }
    }

    // Scroll areas inside the email cannot scroll in a painted page, so they
    // are expanded to show all of their content.
    if expand && expand_scroll_areas(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Columns too narrow for their unbreakable content get widened.
    if widen_squeezed_columns(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Words a little too wide for their cell stay whole, running into its
    // padding as in a browser.
    if keep_words_whole_in_cells(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Text cut short by its box ends in "…", once the boxes have their
    // final widths.
    if ellipsize_overflowing_text(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }

    // Lines between rows that Blitz's collapsed borders would lose.
    if separate_collapsed_borders(doc) > 0 {
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }
}

/// Lays out a [`start`]ed document with whatever downloads arrived, and
/// paints its first strip. (Inline `data:` images arrive while parsing.)
pub(crate) fn finish(started: Started) -> (BaseDocument, Painting, Page) {
    let Started {
        mut doc,
        loader,
        options,
        expand,
    } = started;
    let scale = options.scale.max(0.5);
    let width = options.width.max(200);
    let physical_width = (width as f32 * scale).round() as u32;
    if options.allow_remote {
        doc.handle_messages();
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
        fix_up(&mut doc, expand);
    }

    // Content wider than the pane (fixed-width tables, expanded scroll
    // areas): keep the page laid out at the pane width, as a browser would,
    // and paint a wider canvas so the overflow can be scrolled to.
    let mut css_width = physical_width as f32 / scale;
    let natural = natural_width(&doc);
    if natural > width as f32 + 1.0 {
        let root = doc.root_element().id;
        let style = doc
            .root_element()
            .element_data()
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        doc.mutate()
            .set_attribute(root, name, &format!("{style};width:{width}px !important"));
        css_width = ((natural.min(MAX_WIDTH).ceil() * scale).round()) / scale;
    }

    // Size the viewport to the content so the whole message is painted, and
    // lay out once at that size (so percentage heights match the whole
    // message). The layout width is pinned, so the height rarely changes;
    // if it does, the canvas follows once more.
    let mut canvas = Canvas::new(css_width, content_height(&doc), scale);
    doc.set_viewport(canvas.viewport());
    doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    let measured = Canvas::new(css_width, content_height(&doc), scale);
    if measured.height.abs_diff(canvas.height) > 1 {
        canvas = measured;
        doc.set_viewport(canvas.viewport());
        doc.resolve_frame(blitz_traits::time::Timestamp::ZERO);
    }
    if canvas.scale < scale {
        tracing::debug!(
            scale,
            paint_scale = canvas.scale,
            "tall page painted at a lower scale"
        );
    }

    let pane = (width as f32 * canvas.scale).round() as u32;
    let wide = if canvas.width > pane {
        wide_rows(
            &doc,
            width as f32,
            canvas.scale,
            canvas.width,
            canvas.height,
        )
    } else {
        Vec::new()
    };
    let painting = Painting {
        options,
        scale: canvas.scale,
        height: canvas.height,
        // Pictures keep their colours in dark mode.
        pictures: if options.dark {
            picture_rects(&doc, canvas.scale)
        } else {
            Vec::new()
        },
        strips: divide(canvas.height, canvas.width.min(pane), &wide),
        selected_rows: None,
    };
    let first = painting
        .strips
        .iter()
        .take_while(|(top, _)| *top < FIRST_ROWS)
        .count();
    let tiles = paint_strips(&mut doc, &painting, 0..first)
        .into_iter()
        .map(|(_, strip)| strip)
        .collect();
    let page = Page {
        key: 0,
        generation: 0,
        options,
        width: canvas.width,
        height: canvas.height,
        scale: canvas.scale,
        places: painting.strips.iter().map(|(_, place)| *place).collect(),
        tiles,
        blocked: loader.blocked.load(Ordering::SeqCst),
        trackers: loader.trackers.sites.clone(),
        truncated: canvas.truncated,
        background: canvas_color(&doc, options.dark),
    };
    (doc, painting, page)
}

/// The background colour of `node`, when it has an opaque one.
fn background_of(node: &blitz_dom::Node) -> Option<[u8; 3]> {
    use blitz_dom::CopyStyleGetters;
    let styles = node.primary_styles()?;
    let color = styles
        .get_background_color()
        .resolve_to_absolute(&styles.clone_color())
        .into_srgb_legacy();
    let [r, g, b, a] = color.raw_components().map(|c| c.clamp(0.0, 1.0));
    (a > 0.0).then(|| [r, g, b].map(|c| (c * 255.0).round() as u8))
}

fn body_of(doc: &BaseDocument) -> Option<&blitz_dom::Node> {
    doc.try_root_element()?.children.iter().find_map(|id| {
        doc.get_node(*id).filter(|n| {
            n.data
                .is_element_with_tag_name(&blitz_dom::local_name!("body"))
        })
    })
}

/// A body's background fills the whole page, as in a browser, where it
/// colours the canvas when the root element has none. Our root is white
/// by default, which kept a grey newsletter's page white around its body.
/// Returns whether it changed.
pub(crate) fn body_colour_fills_the_page(doc: &mut BaseDocument) -> bool {
    let Some(root) = doc.try_root_element() else {
        return false;
    };
    let root_id = root.id;
    if background_of(root) != Some([255, 255, 255]) {
        return false;
    }
    let Some([r, g, b]) = body_of(doc).and_then(background_of) else {
        return false;
    };
    if [r, g, b] == [255, 255, 255] {
        return false;
    }
    let style = root
        .element_data()
        .and_then(|el| el.attr(blitz_dom::local_name!("style")))
        .unwrap_or("")
        .trim()
        .trim_end_matches(';')
        .to_owned();
    let name = blitz_dom::QualName::new(
        None,
        blitz_dom::Namespace::from(""),
        blitz_dom::local_name!("style"),
    );
    doc.mutate().set_attribute(
        root_id,
        name,
        &format!("{style};background-color:rgb({r},{g},{b}) !important"),
    );
    true
}

/// The colour the page is painted on, chosen as Blitz's painter does: the
/// root element's background, or the body's when the root has none.
fn canvas_color(doc: &BaseDocument, dark: bool) -> [u8; 3] {
    let color = doc
        .try_root_element()
        .and_then(background_of)
        .or_else(|| body_of(doc).and_then(background_of));
    let [r, g, b] = color.unwrap_or([255, 255, 255]);
    if dark {
        let mut pixel = [r, g, b, 255];
        darken(&mut pixel, 1, 0, 1, &[]);
        [pixel[0], pixel[1], pixel[2]]
    } else {
        [r, g, b]
    }
}

/// Divides a page `height` rows tall into strips. They end where wide
/// content (`wide`: rows `[top, bottom)` and the width they are painted at,
/// sorted, not overlapping) starts or stops.
fn divide(height: u32, pane_width: u32, wide: &[(u32, u32, u32)]) -> Vec<(u32, Place)> {
    let mut strips = Vec::new();
    let mut y = 0;
    while y < height {
        let (wide, end, width) = match wide.iter().find(|(_, bottom, _)| *bottom > y) {
            Some(&(top, bottom, width)) if top <= y => (true, bottom, width),
            Some(&(top, ..)) => (false, top, pane_width),
            None => (false, height, pane_width),
        };
        let place = Place {
            width,
            height: TILE_HEIGHT.min(end.min(height) - y),
            wide,
        };
        strips.push((y, place));
        y += place.height;
    }
    strips
}

/// Paints strips by number, scrolling the document under a strip-sized
/// window.
pub(crate) fn paint_strips(
    doc: &mut BaseDocument,
    painting: &Painting,
    strips: impl IntoIterator<Item = usize>,
) -> Vec<(usize, Strip)> {
    let mut tiles = Vec::new();
    for index in strips {
        let Some(&(y, place)) = painting.strips.get(index) else {
            continue;
        };
        let Place {
            width: w,
            height: h,
            wide,
        } = place;
        doc.set_viewport_scroll(blitz_dom::Point {
            x: 0.0,
            y: f64::from(y) / f64::from(painting.scale),
        });
        let mut pixels = anyrender::render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| blitz_paint::paint_scene(scene, doc, painting.scale as f64, w, h, 0, 0),
            w,
            h,
        );
        if painting.options.dark {
            darken(&mut pixels, w, y, h, &painting.pictures);
        }
        let strip = Strip {
            pixels: Arc::new(pixels),
            width: w,
            height: h,
            wide,
        };
        tiles.push((index, strip));
    }
    // Link lookups use unscrolled coordinates.
    doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 0.0 });
    tiles
}

/// Physical rows holding elements that reach past `pane` (CSS pixels), with
/// how far right they reach, merged when close together so a run of wide
/// tables scrolls as one.
pub(crate) fn wide_rows(
    doc: &BaseDocument,
    pane: f32,
    scale: f32,
    width: u32,
    height: u32,
) -> Vec<(u32, u32, u32)> {
    /// Gaps smaller than this (CSS pixels) between wide stretches are joined.
    const JOIN: f32 = 48.0;
    let mut rows: Vec<(f32, f32, f32)> = doc
        .tree()
        .iter()
        .filter(|(_, node)| node.is_element())
        .filter_map(|(_, node)| {
            let at = node.absolute_position(0.0, 0.0);
            let size = node.final_layout().size;
            let right = at.x + size.width;
            (right > pane + 1.0 && size.height > 0.0).then_some((at.y, at.y + size.height, right))
        })
        .filter(|(top, bottom, right)| top.is_finite() && bottom.is_finite() && right.is_finite())
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f32, f32, f32)> = Vec::new();
    for (top, bottom, right) in rows {
        match merged.last_mut() {
            Some(last) if top <= last.1 + JOIN => {
                last.1 = last.1.max(bottom);
                last.2 = last.2.max(right);
            }
            _ => merged.push((top, bottom, right)),
        }
    }
    merged
        .into_iter()
        .map(|(top, bottom, right)| {
            (
                ((top * scale).floor().max(0.0) as u32).min(height),
                ((bottom * scale).ceil().max(0.0) as u32).min(height),
                ((right * scale).ceil() as u32).clamp(1, width),
            )
        })
        .filter(|(top, bottom, _)| bottom > top)
        .collect()
}

/// The right edge of the widest laid-out element, in CSS pixels.
pub(crate) fn natural_width(doc: &BaseDocument) -> f32 {
    if std::env::var_os("MAIL_RENDER_DEBUG_WIDTH").is_some() {
        let mut widest: Vec<(f32, String)> = doc
            .tree()
            .iter()
            .filter_map(|(_, n)| {
                let el = n.element_data()?;
                let right = n.absolute_position(0.0, 0.0).x + n.final_layout().size.width;
                Some((
                    right,
                    format!(
                        "<{}> class={:?} style={:?} h={}",
                        AsRef::<str>::as_ref(&el.name.local),
                        el.attr(blitz_dom::local_name!("class")),
                        el.attr(blitz_dom::local_name!("style"))
                            .map(|s| s.chars().take(80).collect::<String>()),
                        n.final_layout().size.height
                    ),
                ))
            })
            .collect();
        widest.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (w, d) in widest.iter().take(6) {
            eprintln!("{w:.0} {d}");
        }
    }
    doc.tree()
        .iter()
        .filter(|(_, node)| node.is_element())
        .map(|(_, node)| node.absolute_position(0.0, 0.0).x + node.final_layout().size.width)
        .filter(|w| w.is_finite())
        .fold(0.0, f32::max)
}
