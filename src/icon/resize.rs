//! Making icons square, and the sizes that menus ask for out of them.

use std::collections::HashMap;
use std::f32::consts::PI;
use std::io::Cursor;

use ico::IconImage;
use png::{ColorType, Transformations};

/// The sizes that are made, each of which has a directory in the theme that
/// every other one falls back to.
const SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];

/// How much each part of a color can differ for it to count as the same one.
const TOLERANCE: u8 = 16;

/// What is at most this opaque can't be told apart from what is transparent.
const TRANSPARENT: u8 = 8;

/// How many pixels on each side the filter looks at, in those of the smaller
/// image.
const SUPPORT: f32 = 3.0;

type Pixel = [u8; 4];

/// Every size of an image, which is made square first. None of them is larger
/// than what it takes to not lose anything.
pub fn every_size(image: &IconImage) -> Vec<IconImage> {
    let image = square(image);
    let from = image.width();
    let enough = SIZES.into_iter().find(|size| *size >= from);

    SIZES
        .into_iter()
        .take_while(|size| enough.is_none_or(|enough| *size <= enough))
        .map(|size| resize(&image, size, size))
        .collect()
}

/// Make an image which is larger than `max` in any direction fit in that, with
/// the same proportions.
pub fn within(image: &IconImage, max: u32) -> IconImage {
    let (width, height) = (image.width(), image.height());
    let longest = width.max(height).max(1);

    if longest <= max {
        return image.clone();
    }

    let scaled = |size: u32| {
        let size = f64::from(size) * f64::from(max) / f64::from(longest);
        (size.round() as u32).max(1)
    };

    resize(image, scaled(width), scaled(height))
}

/// Decode a PNG of any type.
pub fn decode(data: &[u8]) -> Option<IconImage> {
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(Transformations::normalize_to_color8() | Transformations::ALPHA);

    let mut reader = decoder.read_info().ok()?;
    let mut out = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut out).ok()?;
    out.truncate(info.buffer_size());

    let pixels = match info.color_type {
        ColorType::Rgba => out,
        ColorType::GrayscaleAlpha => {
            let pixels = out.as_chunks::<2>().0.iter();
            pixels.flat_map(|[l, a]| [*l, *l, *l, *a]).collect()
        }
        _ => return None,
    };

    let size = u64::from(info.width) * u64::from(info.height) * 4;
    let is_whole = u64::try_from(pixels.len()) == Ok(size);
    is_whole.then(|| IconImage::from_rgba_data(info.width, info.height, pixels))
}

/// Put an image in the middle of a square one.
fn square(image: &IconImage) -> IconImage {
    let (width, height) = (image.width(), image.height());

    if width == height {
        return image.clone();
    }

    let size = width.max(height);
    let fill = background(image);
    let pixels = image.rgba_data().as_chunks::<4>().0;

    let rows = pixels.chunks(width.max(1) as usize);
    let (left, top) = ((size - width) / 2, (size - height) / 2);
    let fills = |count: u32| std::iter::repeat_n(fill, count as usize);

    let mut out = Vec::with_capacity(size as usize * size as usize * 4);
    out.extend(fills(top * size).flatten());

    for row in rows {
        out.extend(fills(left).flatten());
        out.extend(row.iter().flatten());
        out.extend(fills(size - width - left).flatten());
    }

    out.extend(fills((size - height - top) * size).flatten());
    IconImage::from_rgba_data(size, size, out)
}

/// What is around the image, going by the outermost pixels. That is a color if
/// at least half of them have it, and otherwise nothing, since there is no
/// telling what an image which goes all the way out is on top of.
fn background(image: &IconImage) -> Pixel {
    const NOTHING: Pixel = [0; 4];

    let (width, height) = (image.width() as usize, image.height() as usize);
    let pixels = image.rgba_data().as_chunks::<4>().0;

    let edge = pixels
        .iter()
        .enumerate()
        .filter(|(at, _)| {
            let (x, y) = (at % width.max(1), at / width.max(1));
            x == 0 || y == 0 || x + 1 == width || y + 1 == height
        })
        .map(|(_, pixel)| *pixel)
        .collect::<Vec<_>>();

    let is_most = |count: usize| count * 2 >= edge.len();
    let is_transparent = |pixel: &Pixel| matches!(pixel, [.., a] if *a <= TRANSPARENT);

    if is_most(edge.iter().filter(|pixel| is_transparent(pixel)).count()) {
        return NOTHING;
    }

    let mut counts = HashMap::<Pixel, usize>::new();

    for pixel in edge.iter().filter(|pixel| !is_transparent(pixel)) {
        *counts.entry(*pixel).or_default() += 1;
    }

    // The same one every time, whatever order they come in.
    let Some((common, _)) = counts
        .iter()
        .max_by_key(|(pixel, count)| (**count, **pixel))
    else {
        return NOTHING;
    };

    let is_same = |pixel: &&Pixel| {
        pixel
            .iter()
            .zip(common)
            .all(|(a, b)| a.abs_diff(*b) <= TOLERANCE)
    };

    if is_most(edge.iter().filter(is_same).count()) {
        *common
    } else {
        NOTHING
    }
}

fn resize(image: &IconImage, width: u32, height: u32) -> IconImage {
    if (image.width(), image.height()) == (width, height) {
        return image.clone();
    }

    // The color of what is transparent means nothing, so it must not leak into
    // what is next to it.
    let premultiply = |pixel: &Pixel| {
        let [r, g, b, a] = pixel.map(f32::from);
        let alpha = a / 255.0;
        [r * alpha, g * alpha, b * alpha, a]
    };

    let pixels = image.rgba_data().as_chunks::<4>().0;
    let (across, down) = (
        weights(image.width(), width),
        weights(image.height(), height),
    );

    // Each of these also turns it on its side.
    let pixels = scale(pixels, image.width(), &across, premultiply);
    let pixels = scale(&pixels, image.height(), &down, |pixel| *pixel);

    let out = pixels.into_iter().flat_map(|[r, g, b, a]| {
        let a = a.clamp(0.0, 255.0);
        let color = |c: f32| if a < 0.5 { 0.0 } else { c * 255.0 / a };
        // This also makes it fit.
        [color(r), color(g), color(b), a].map(|c| c.round() as u8)
    });

    IconImage::from_rgba_data(width, height, out.collect())
}

/// Scale every row, which then are the columns of what is returned.
fn scale<T>(
    pixels: &[T],
    width: u32,
    weights: &[(usize, Vec<f32>)],
    parts: impl Fn(&T) -> [f32; 4],
) -> Vec<[f32; 4]> {
    let mut out = Vec::new();

    for (start, weights) in weights {
        for row in pixels.chunks(width.max(1) as usize) {
            let mut sum = [0.0; 4];

            for (pixel, weight) in row.iter().skip(*start).zip(weights) {
                for (sum, value) in sum.iter_mut().zip(parts(pixel)) {
                    *sum += value * weight;
                }
            }

            out.push(sum);
        }
    }

    out
}

/// Where to start for each pixel of what is `to` wide, and how much to use of
/// those from there on. This is the Lanczos filter.
fn weights(from: u32, to: u32) -> Vec<(usize, Vec<f32>)> {
    let ratio = from as f32 / to as f32;
    let spread = ratio.max(1.0);

    let weight = |x: f32| {
        let x = x * PI;

        if x.abs() < 1e-4 {
            1.0
        } else if x.abs() >= SUPPORT * PI {
            0.0
        } else {
            SUPPORT * x.sin() * (x / SUPPORT).sin() / (x * x)
        }
    };

    (0..to)
        .map(|i| {
            let center = (i as f32 + 0.5) * ratio;
            let start = (center - SUPPORT * spread).floor().max(0.0) as u32;
            let end = ((center + SUPPORT * spread).ceil() as u32).min(from);

            let weights = (start..end).map(|x| weight((x as f32 + 0.5 - center) / spread));
            let mut weights = weights.collect::<Vec<_>>();
            let sum = weights.iter().sum::<f32>();

            for weight in &mut weights {
                *weight /= sum;
            }

            (start as usize, weights)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use ico::IconImage;

    use super::{Pixel, background, decode, every_size, square};

    const RED: Pixel = [200, 10, 20, 255];
    const WHITE: Pixel = [255; 4];
    const NONE: Pixel = [0; 4];

    fn image(width: u32, height: u32, color: impl Fn(u32, u32) -> Pixel) -> IconImage {
        let pixels = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
        let pixels = pixels.flat_map(|(x, y)| color(x, y)).collect();
        IconImage::from_rgba_data(width, height, pixels)
    }

    fn at(image: &IconImage, x: u32, y: u32) -> Pixel {
        let pixels = image.rgba_data().as_chunks::<4>().0;
        pixels[(y * image.width() + x) as usize]
    }

    #[test]
    fn sizes() {
        for (size, expected) in [
            (1, &[16][..]),
            (16, &[16]),
            (17, &[16, 24]),
            (100, &[16, 24, 32, 48, 64, 128]),
            (512, &[16, 24, 32, 48, 64, 128, 256, 512]),
            (1024, &[16, 24, 32, 48, 64, 128, 256, 512]),
        ] {
            let sizes = every_size(&image(size, size, |_, _| RED));
            let found = sizes.iter().map(|i| (i.width(), i.height()));
            let expected = expected.iter().map(|size| (*size, *size));
            assert!(found.eq(expected), "{size}");

            for image in sizes {
                let pixels = image.rgba_data().as_chunks::<4>().0;
                assert!(pixels.iter().all(|pixel| *pixel == RED), "{size}");
            }
        }

        // What already has the right size is left as it is.
        let noise = image(32, 32, |x, y| [x as u8 * 8, y as u8 * 8, 7, 255 - x as u8]);
        let sizes = every_size(&noise);
        assert_eq!(sizes[2].rgba_data(), noise.rgba_data());
    }

    /// What is transparent has a color as well, which is not to be seen.
    #[test]
    fn colors_do_not_leak() {
        let half = image(64, 64, |x, _| if x < 32 { RED } else { [0, 255, 0, 0] });

        for size in every_size(&half) {
            let width = size.width();
            assert_eq!(at(&size, 0, 0), RED);
            assert_eq!(at(&size, width - 1, 0)[3], 0);

            for pixel in size.rgba_data().as_chunks::<4>().0 {
                assert!(pixel[3] < 16 || pixel[1] < 20, "{width}: {pixel:?}");
            }
        }
    }

    #[test]
    fn squares() {
        let logo = |background: Pixel| {
            move |x: u32, y: u32| match (x, y) {
                (2..6, 1..3) => RED,
                _ => background,
            }
        };

        for background in [WHITE, NONE, [10, 20, 30, 128]] {
            for (width, height) in [(9, 4), (8, 4)] {
                let wide = square(&image(width, height, logo(background)));
                assert_eq!((wide.width(), wide.height()), (width, width));
                let top = (width - height) / 2;

                for (x, y) in (0..width).flat_map(|x| (0..width).map(move |y| (x, y))) {
                    let expected = match y.checked_sub(top) {
                        Some(y) if y < height => logo(background)(x, y),
                        _ => background,
                    };
                    assert_eq!(at(&wide, x, y), expected, "{x} {y}");
                }
            }
        }

        let tall = square(&image(3, 8, |_, _| RED));
        assert_eq!((tall.width(), tall.height()), (8, 8));
        assert!(
            tall.rgba_data()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == RED)
        );
    }

    #[test]
    fn backgrounds() {
        // Compression makes it slightly different from one pixel to the next.
        let noisy = image(20, 10, |x, y| [250 + (x * y % 5) as u8, 251, 252, 255]);
        assert!(background(&noisy).iter().all(|c| *c >= 250));

        // There is not any one color that goes around this one.
        let photo = image(40, 20, |x, y| [x as u8 * 6, y as u8 * 12, 128, 255]);
        assert_eq!(background(&photo), NONE);

        // Something sticks out of it, on either side of being most of it.
        for (covered, expected) in [(8, WHITE), (22, RED)] {
            let image = image(20, 4, |x, y| match y {
                0 if x < covered => RED,
                3 if x + 20 < covered + 18 => RED,
                _ => WHITE,
            });
            assert_eq!(background(&image), expected, "{covered}");
        }

        // What can be seen through is the same whatever color it has.
        let clear = image(20, 4, |x, y| [x as u8 * 12, y as u8 * 60, 9, 0]);
        assert_eq!(background(&clear), NONE);

        for (width, height) in [(1, 1), (1, 5), (5, 1), (2, 1)] {
            assert_eq!(background(&image(width, height, |_, _| RED)), RED);
        }
    }

    #[test]
    fn types() {
        let encode = |color, depth, data: &[u8], palette: Option<&[u8]>| {
            let mut out = Vec::new();
            let mut encoder = png::Encoder::new(&mut out, 2, 1);
            encoder.set_color(color);
            encoder.set_depth(depth);

            if let Some(palette) = palette {
                encoder.set_palette(palette.to_vec());
                encoder.set_trns(vec![255, 0]);
            }

            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(data).unwrap();
            writer.finish().unwrap();
            decode(&out).unwrap().rgba_data().to_vec()
        };

        use png::BitDepth::{Eight, One, Sixteen};
        use png::ColorType::{Grayscale, GrayscaleAlpha, Indexed, Rgb, Rgba};

        let opaque = [1, 2, 3, 255, 4, 5, 6, 255];
        assert_eq!(encode(Rgb, Eight, &[1, 2, 3, 4, 5, 6], None), opaque);
        assert_eq!(encode(Rgba, Eight, &opaque, None), opaque);
        let wide = opaque.iter().flat_map(|c| [*c, *c]).collect::<Vec<_>>();
        assert_eq!(encode(Rgba, Sixteen, &wide, None), opaque);

        let gray = [7, 7, 7, 255, 9, 9, 9, 255];
        assert_eq!(encode(Grayscale, Eight, &[7, 9], None), gray);
        assert_eq!(encode(GrayscaleAlpha, Eight, &[7, 255, 9, 255], None), gray);

        let palette = [1, 2, 3, 4, 5, 6];
        assert_eq!(
            encode(Indexed, One, &[0b0100_0000], Some(&palette)),
            [1, 2, 3, 255, 4, 5, 6, 0]
        );

        assert!(decode(b"x").is_none());
    }
}
