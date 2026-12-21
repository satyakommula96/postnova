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
}

impl Picture {
    /// What the painted pixel (x, y), inside the picture, shows.
    fn shows(&self, x: u32, y: u32) -> Shown {
        if self.page {
            return Shown::Edge;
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
        p[3] < 128 || p[0].min(p[1]).min(p[2]) >= 150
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
                if bits[at(nx, ny)] == Shown::Picture && light(x0 + nx, y0 + ny) {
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
            })
        })
        .collect()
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
                Some(Shown::Edge) | None => {}
            }
            let (r, g, b) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
            let shift = 255 - r.max(g).max(b) - r.min(g).min(b);
            for (c, v) in px[..3].iter_mut().zip([r, g, b]) {
                let inverted = v + shift;
                *c = (FLOOR + inverted * RANGE_NUM / 255).clamp(0, 255) as u8;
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
        };
        picture.shows(x, y)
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
