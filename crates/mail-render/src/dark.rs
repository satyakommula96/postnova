// SPDX-License-Identifier: GPL-3.0-only

//! Dark mode: darkening the painted page around its pictures.

use super::*;

/// A picture dark mode leaves untouched, all but the page background
/// drawn into its corners.
pub(crate) struct Picture {
    /// Where it is painted: x0, y0, x1, y1, in painted pixels.
    rect: (u32, u32, u32, u32),
    /// The image's own width and height, in its pixels.
    size: (u32, u32),
    /// Its corners that show the page (see [`page_corners`]).
    corners: Vec<Corner>,
    /// All of it is page decoration (see [`decoration`]).
    page: bool,
    /// Its `border-radius` from the top left, clockwise, across and down,
    /// in painted pixels: the page shows outside it.
    radii: [(f32, f32); 4],
}

/// A patch in an image's corner, in the image's pixels: a box and, row
/// by row, what each of its pixels is.
#[derive(Clone)]
struct Corner {
    x0: u32,
    y0: u32,
    width: u32,
    bits: Vec<Shown>,
}

/// What a pixel of a picture shows, for dark mode.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    /// The picture: its colours are kept.
    Picture,
    /// White paper drawn into the picture: painted as dark paper.
    Page,
    /// Where the page shows through, or blends into the picture along a
    /// patch's edge: darkened as the page is.
    Edge,
    /// The picture with this much (of 255) of the white page through it:
    /// its see-through edge.
    Blend(u8),
}

impl Picture {
    /// What the painted pixel (x, y), inside the picture, shows.
    fn shows(&self, x: u32, y: u32) -> Shown {
        if self.page {
            return Shown::Edge;
        }
        match self.outside_radius(x, y) {
            0 => {}
            255 => return Shown::Edge,
            page => return Shown::Blend(page),
        }
        if self.corners.is_empty() {
            return Shown::Picture;
        }
        let (x0, y0, x1, y1) = self.rect;
        let ix = u64::from(x - x0) * u64::from(self.size.0) / u64::from((x1 - x0).max(1));
        let iy = u64::from(y - y0) * u64::from(self.size.1) / u64::from((y1 - y0).max(1));
        let (ix, iy) = (ix as u32, iy as u32);
        self.corners
            .iter()
            .find_map(|c| {
                let height = c.bits.len() as u32 / c.width.max(1);
                (ix >= c.x0 && iy >= c.y0 && ix < c.x0 + c.width && iy < c.y0 + height)
                    .then(|| c.bits[((iy - c.y0) * c.width + ix - c.x0) as usize])
                    .filter(|&s| s != Shown::Picture)
            })
            .unwrap_or(Shown::Picture)
    }

    /// How much (of 255) of the painted pixel (x, y) is outside the
    /// picture's rounded corners.
    fn outside_radius(&self, x: u32, y: u32) -> u8 {
        let (x0, y0, x1, y1) = self.rect;
        let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
        // From each corner inwards.
        let (left, top) = (x - x0 as f32, y - y0 as f32);
        let (right, bottom) = (x1 as f32 - x, y1 as f32 - y);
        [(left, top), (right, top), (right, bottom), (left, bottom)]
            .into_iter()
            .zip(self.radii)
            .filter(|&((dx, dy), (rx, ry))| dx < rx && dy < ry)
            .map(|((dx, dy), (rx, ry))| {
                let out = ((rx - dx) / rx).hypot((ry - dy) / ry) - 1.0;
                ((out * rx.min(ry) + 0.5).clamp(0.0, 1.0) * 255.0) as u8
            })
            .max()
            .unwrap_or(0)
    }
}

/// An element's `border-radius` in painted pixels, as [`Picture::radii`],
/// for its content box of `size`, inside borders and padding of `inset`.
fn corner_radii(
    node: &blitz_dom::Node,
    inset: (f32, f32),
    size: (f32, f32),
    scale: f32,
) -> [(f32, f32); 4] {
    use style::values::computed::CSSPixelLength;
    let Some(styles) = node.primary_styles() else {
        return [(0.0, 0.0); 4];
    };
    let border = styles.get_border();
    let whole = node.final_layout().size;
    let radii = [
        &border.border_top_left_radius,
        &border.border_top_right_radius,
        &border.border_bottom_right_radius,
        &border.border_bottom_left_radius,
    ]
    .map(|r| {
        (
            r.0.width.0.resolve(CSSPixelLength::new(whole.width)).px() - inset.0,
            r.0.height.0.resolve(CSSPixelLength::new(whole.height)).px() - inset.1,
        )
    })
    .map(|(x, y)| (x.max(0.0), y.max(0.0)));
    // Radii that do not fit next to each other all shrink alike.
    let [a, b, c, d] = radii;
    let fit = [
        size.0 / (a.0 + b.0),
        size.0 / (c.0 + d.0),
        size.1 / (a.1 + d.1),
        size.1 / (b.1 + c.1),
    ]
    .into_iter()
    .filter(|f| f.is_finite())
    .fold(1.0, f32::min);
    radii.map(|(x, y)| (x * fit * scale, y * fit * scale))
}

/// The corners of an SVG picture that show the page, painted `width` x
/// `height` to find them.
fn svg_corners(svg: &blitz_dom::node::SvgImageData, width: u32, height: u32) -> Vec<Corner> {
    let size = svg.tree.size();
    if !(3..=1024).contains(&width) || !(3..=1024).contains(&height) {
        return Vec::new();
    }
    let fit = kurbo::Affine::scale_non_uniform(
        f64::from(width) / f64::from(size.width()),
        f64::from(height) / f64::from(size.height()),
    );
    let pixels = anyrender::render_to_buffer::<VelloCpuImageRenderer, _>(
        |scene| anyrender_svg::render_svg_tree(scene, &svg.tree, fit),
        width,
        height,
    );
    page_corners(&pixels, width, height)
}

/// Patches of near-white or transparent pixels closed off in an image's
/// corners: rounded corners drawn on white paper (a JPEG has no
/// transparency), which would stay white on a dark page. A patch counts
/// only if it ends before reaching 48 pixels into the image, or the
/// image's far side, so a white background or a frame running along the
/// image is left alone. Light pixels around a patch are where it blends
/// into the picture. `data` is RGBA.
fn page_corners(data: &[u8], width: u32, height: u32) -> Vec<Corner> {
    // How far into the image a corner's patch may reach.
    let (reach_x, reach_y) = (48.min(width), 48.min(height));
    if reach_x < 3 || reach_y < 3 || data.len() < (width * height * 4) as usize {
        return Vec::new();
    }
    let pixel = |x: u32, y: u32| {
        let i = ((y * width + x) * 4) as usize;
        [data[i], data[i + 1], data[i + 2], data[i + 3]]
    };
    let paper = |x: u32, y: u32| {
        let p = pixel(x, y);
        p[3] < 16 || (p[0] >= 215 && p[1] >= 215 && p[2] >= 215)
    };
    let light = |x: u32, y: u32| {
        let p = pixel(x, y);
        p[0].min(p[1]).min(p[2]) >= 150
    };
    let mut corners = Vec::new();
    for (right, bottom) in [(false, false), (true, false), (false, true), (true, true)] {
        let x0 = if right { width - reach_x } else { 0 };
        let y0 = if bottom { height - reach_y } else { 0 };
        let (cx, cy) = (
            if right { reach_x - 1 } else { 0 },
            if bottom { reach_y - 1 } else { 0 },
        );
        if !paper(x0 + cx, y0 + cy) {
            continue;
        }
        let at = |x: u32, y: u32| (y * reach_x + x) as usize;
        let near = |x: u32, y: u32| {
            [
                (x.wrapping_sub(1), y),
                (x + 1, y),
                (x, y.wrapping_sub(1)),
                (x, y + 1),
            ]
            .into_iter()
            .filter(|&(nx, ny)| nx < reach_x && ny < reach_y)
        };
        let mut bits = vec![Shown::Picture; (reach_x * reach_y) as usize];
        // Transparent pixels show the page itself: darkened with it.
        let shown = |x: u32, y: u32| {
            if pixel(x0 + x, y0 + y)[3] < 16 {
                Shown::Edge
            } else {
                Shown::Page
            }
        };
        let mut stack = vec![(cx, cy)];
        bits[at(cx, cy)] = shown(cx, cy);
        let mut closed = true;
        while let Some((x, y)) = stack.pop() {
            // The patch reaches the box's inner edges: not a corner.
            let inner_x = if right { x == 0 } else { x == reach_x - 1 };
            let inner_y = if bottom { y == 0 } else { y == reach_y - 1 };
            if inner_x || inner_y {
                closed = false;
                break;
            }
            for (nx, ny) in near(x, y) {
                if bits[at(nx, ny)] == Shown::Picture && paper(x0 + nx, y0 + ny) {
                    bits[at(nx, ny)] = shown(nx, ny);
                    stack.push((nx, ny));
                }
            }
        }
        if !closed {
            continue;
        }
        let page: Vec<(u32, u32)> = (0..reach_y)
            .flat_map(|y| (0..reach_x).map(move |x| (x, y)))
            .filter(|&(x, y)| bits[at(x, y)] != Shown::Picture)
            .collect();
        for (x, y) in page {
            for (nx, ny) in near(x, y) {
                if bits[at(nx, ny)] != Shown::Picture {
                    continue;
                }
                let alpha = pixel(x0 + nx, y0 + ny)[3];
                if alpha < 240 {
                    bits[at(nx, ny)] = Shown::Blend(255 - alpha);
                } else if light(x0 + nx, y0 + ny) {
                    bits[at(nx, ny)] = Shown::Edge;
                }
            }
        }
        corners.push(Corner {
            x0,
            y0,
            width: reach_x,
            bits,
        });
    }
    corners
}

/// Whether an image is a thin strip drawn mostly in white: the rounded
/// end of a bar, a divider or a spacer, part of the white page it was
/// made for. Dark mode darkens it with the page, so its lines stay and
/// its white turns dark. `data` is RGBA.
fn decoration(data: &[u8], width: u32, height: u32) -> bool {
    if width.min(height) > 12 || data.len() < (width * height * 4) as usize {
        return false;
    }
    let pixels = data
        .as_chunks::<4>()
        .0
        .iter()
        .take((width * height) as usize);
    let light = pixels
        .clone()
        .filter(|p| p[3] < 16 || (p[0] >= 215 && p[1] >= 215 && p[2] >= 215))
        .count();
    light * 10 >= pixels.count() * 6
}

/// Images and other pictures, which dark mode leaves untouched but for
/// the page showing in their corners.
pub(crate) fn picture_rects(doc: &BaseDocument, scale: f32) -> Vec<Picture> {
    doc.tree()
        .iter()
        .filter_map(|(_, node)| {
            let el = node.element_data()?;
            let tag: &str = el.name.local.as_ref();
            if !matches!(tag, "img" | "svg" | "video" | "canvas" | "picture") {
                return None;
            }
            // An image not loaded (remote images are blocked) shows only
            // the white page under it, which must darken with the rest.
            if tag == "img"
                && !el
                    .image_data()
                    .is_some_and(|d| !matches!(d, blitz_dom::node::ImageData::None))
            {
                return None;
            }
            // The image is drawn in the content box.
            let pos = node.absolute_position(0.0, 0.0);
            let layout = node.final_layout();
            let (left, top) = (
                layout.border.left + layout.padding.left,
                layout.border.top + layout.padding.top,
            );
            let size = layout.content_box_size();
            if size.width < 1.0 || size.height < 1.0 {
                return None;
            }
            let px = |v: f32| (v.max(0.0) * scale).round() as u32;
            let (corners, page, image) = match el.image_data() {
                Some(blitz_dom::node::ImageData::Raster(r)) => {
                    let data: &[u8] = r.data.as_ref();
                    if decoration(data, r.width, r.height) {
                        (Vec::new(), true, (r.width, r.height))
                    } else {
                        (
                            page_corners(data, r.width, r.height),
                            false,
                            (r.width, r.height),
                        )
                    }
                }
                Some(blitz_dom::node::ImageData::Svg(svg)) => {
                    let (w, h) = (px(size.width).max(1), px(size.height).max(1));
                    (svg_corners(svg, w, h), false, (w, h))
                }
                _ => (Vec::new(), false, (1, 1)),
            };
            Some(Picture {
                rect: (
                    px(pos.x + left),
                    px(pos.y + top),
                    px(pos.x + left + size.width),
                    px(pos.y + top + size.height),
                ),
                size: image,
                corners,
                page,
                radii: corner_radii(node, (left, top), (size.width, size.height), scale),
            })
        })
        .collect()
}

/// How bright a colour looks, of 255: green counts most, blue least.
fn brightness([r, g, b]: [i32; 3]) -> i32 {
    (54 * r + 183 * g + 19 * b) / 256
}

/// Inverts lightness while keeping hue and saturation, then maps it into a
/// dark range: white paper becomes a dark grey, dark text light grey, and
/// coloured links and buttons stay recognisable. `top` is the tile's first
/// row in the page; pixels inside `skip` rectangles are left alone.
pub(crate) fn darken(pixels: &mut [u8], width: u32, top: u32, height: u32, skip: &[Picture]) {
    // Lightness inversion in HSL: c' = c + 255 - max - min.
    // Then compress into [FLOOR, FLOOR + RANGE] so the page is not pure black.
    const FLOOR: i32 = 30;
    const RANGE_NUM: i32 = 200;
    // How bright a colour that looked dark on white is made at least.
    const READABLE: i32 = 130;
    let row_skips: Vec<&Picture> = skip
        .iter()
        .filter(|p| p.rect.3 > top && p.rect.1 < top + height)
        .collect();
    for row in 0..height {
        let y = top + row;
        let spans: Vec<&Picture> = row_skips
            .iter()
            .filter(|p| p.rect.1 <= y && y < p.rect.3)
            .copied()
            .collect();
        let line = &mut pixels[(row * width * 4) as usize..((row + 1) * width * 4) as usize];
        for (x, px) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = x as u32;
            match spans
                .iter()
                .find(|p| p.rect.0 <= x && x < p.rect.2)
                .map(|p| p.shows(x, y))
            {
                Some(Shown::Picture) => continue,
                // The page drawn into a picture was white paper.
                Some(Shown::Page) => px[..3].copy_from_slice(&[255, 255, 255]),
                // White was blended in: dark paper takes its place.
                Some(Shown::Blend(page)) => {
                    let less = (255 - FLOOR) * i32::from(page) / 255;
                    for c in &mut px[..3] {
                        *c = (i32::from(*c) - less).max(0) as u8;
                    }
                    continue;
                }
                Some(Shown::Edge) | None => {}
            }
            let (r, g, b) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
            let shift = 255 - r.max(g).max(b) - r.min(g).min(b);
            let mut inverted = [r + shift, g + shift, b + shift];
            // The same lightness looks much darker in blue than in yellow:
            // blue links would stay dark. What looked dark is lifted until
            // it reads on the dark page.
            // (Greys, most of a page, invert exactly.)
            let short = if r == g && g == b {
                0
            } else {
                (255 - brightness([r, g, b])).min(READABLE) - brightness(inverted)
            };
            if short > 0 {
                let room = 255 - brightness(inverted);
                inverted = inverted.map(|v| v + (255 - v) * short / room);
            }
            for (c, v) in px[..3].iter_mut().zip(inverted) {
                *c = (FLOOR + v * RANGE_NUM / 255).clamp(0, 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An orange `width` x `height` RGBA image, white where `white` says.
    fn image(width: u32, height: u32, white: impl Fn(u32, u32) -> bool) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                if white(x, y) {
                    [255, 255, 255, 255]
                } else {
                    [230, 110, 30, 255]
                }
            })
            .collect()
    }

    fn shown(corners: &[Corner], x: u32, y: u32) -> Shown {
        let picture = Picture {
            rect: (0, 0, 60, 30),
            size: (60, 30),
            corners: corners.to_vec(),
            page: false,
            radii: [(0.0, 0.0); 4],
        };
        picture.shows(x, y)
    }

    #[test]
    fn dark_colours_become_readable_on_the_dark_page() {
        let dark = |[r, g, b]: [u8; 3]| {
            let mut pixel = [r, g, b, 255];
            darken(&mut pixel, 1, 0, 1, &[]);
            [pixel[0], pixel[1], pixel[2]].map(i32::from)
        };
        // A browser's link blue, and others that are easily too dark.
        for colour in [[0, 0, 238], [0, 0, 128], [17, 85, 204], [204, 0, 0]] {
            let [r, g, b] = dark(colour);
            assert!(brightness([r, g, b]) >= 125, "{colour:?}: {r} {g} {b}");
        }
        let [r, g, b] = dark([0, 0, 238]);
        assert!(b > r + 60 && b > g + 60, "still blue: {r} {g} {b}");
        // White paper and black text are as they were.
        assert_eq!(dark([255, 255, 255]), [30, 30, 30]);
        assert_eq!(dark([0, 0, 0]), [230, 230, 230]);
    }

    #[test]
    fn white_rounded_corners_drawn_into_an_image_are_page() {
        // A banner with rounded corners of radius 10 on white paper.
        let r = 10.0f32;
        let outside = |x: u32, y: u32| {
            let (w, h) = (60.0, 30.0);
            let cx = (x as f32 + 0.5).clamp(r, w - r);
            let cy = (y as f32 + 0.5).clamp(r, h - r);
            (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy) > r
        };
        let data = image(60, 30, outside);
        let corners = page_corners(&data, 60, 30);
        assert_eq!(corners.len(), 4, "all four corners");
        for (x, y) in [(0, 0), (59, 0), (0, 29), (59, 29)] {
            assert!(shown(&corners, x, y) == Shown::Page, "corner {x},{y}");
        }
        assert!(shown(&corners, 30, 15) == Shown::Picture, "the middle");
        assert!(
            shown(&corners, 12, 2) == Shown::Picture,
            "the banner by a corner"
        );
    }

    #[test]
    fn thin_white_pictures_are_page_decoration() {
        // The rounded white end of a bar, with an orange curve.
        let cap = image(6, 48, |x, y| x > 0 && y > 0 && y < 47);
        assert!(decoration(&cap, 6, 48));
        // A white spacer.
        assert!(decoration(&image(1, 1, |_, _| true), 1, 1));
        // A thin orange rule, and a wide white picture, are pictures.
        assert!(!decoration(&image(200, 2, |_, _| false), 200, 2));
        assert!(!decoration(&image(60, 30, |_, _| true), 60, 30));
    }

    #[test]
    fn white_backgrounds_and_frames_stay_white() {
        // A logo on white: the white runs all around it.
        let logo = image(60, 30, |x, y| {
            !(20..40).contains(&x) || !(10..20).contains(&y)
        });
        assert!(page_corners(&logo, 60, 30).is_empty());
        // A white frame along the edges.
        let frame = image(60, 30, |x, y| x == 0 || y == 0 || x == 59 || y == 29);
        assert!(page_corners(&frame, 60, 30).is_empty());
    }
}
