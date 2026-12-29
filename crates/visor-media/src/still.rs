//! Images added as clips: read here, not by FFmpeg (packaged builds have no
//! decoders for them), and drawn once into a video of the recording's frame
//! size, which every reader then plays like any other.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, anyhow, bail};
use image::{DynamicImage, ImageDecoder, ImageReader, RgbImage, imageops};
use visor_core::project::fit_rect;
use visor_core::still::{STILL_LEN, STILL_MAX, STILL_SHOWN};
use visor_core::{Micros, PixelFormat, Plane, VideoFrame};

use crate::VideoWriter;

/// The kinds of image that can be added.
pub const IMAGE_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

/// The picture is repeated this often: well under what a reader decodes
/// through before seeking instead.
const EVERY: Micros = 1_000_000;
/// A keyframe every this many of them, so a seek decodes few.
const KEYFRAMES: Micros = 10;
/// The longest side hardware H.264 encoders take.
const MAX_SIDE: u32 = 4096;

/// Whether `path` is named like an image that can be added.
pub fn is_image_file(path: &Path) -> bool {
    crate::import::has_extension(path, &IMAGE_EXTENSIONS)
}

/// Reads an image, upright, what's transparent in it black.
pub(crate) fn read(path: &Path) -> anyhow::Result<RgbImage> {
    let read = || -> image::ImageResult<DynamicImage> {
        let mut decoder = ImageReader::open(path)?
            .with_guessed_format()?
            .into_decoder()?;
        // One whose turn can't be read is shown as it is.
        let turn = decoder.orientation();
        let mut image = DynamicImage::from_decoder(decoder)?;
        if let Ok(turn) = turn {
            image.apply_orientation(turn);
        }
        Ok(image)
    };
    let image = read().context("can't read this image")?;
    if !image.color().has_alpha() {
        return Ok(image.into_rgb8());
    }
    let image = image.into_rgba8();
    Ok(RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let [r, g, b, a] = image.get_pixel(x, y).0;
        let over_black = |v: u8| ((u16::from(v) * u16::from(a) + 127) / 255) as u8;
        image::Rgb([r, g, b].map(over_black))
    }))
}

/// The size to draw images at for a recording with frames of size `frame`:
/// the same, made even and no larger than encoders take.
pub(crate) fn drawn_size(frame: (u32, u32)) -> (u32, u32) {
    let (w, h) = (u64::from(frame.0.max(2)), u64::from(frame.1.max(2)));
    let long = w.max(h);
    let to = long.min(u64::from(MAX_SIDE));
    let side = |v: u64| ((v * to / long) as u32 & !1).max(2);
    (side(w), side(h))
}

/// `image`, whole, in the middle of a black frame of `size`.
fn draw(image: &RgbImage, size: (u32, u32)) -> VideoFrame {
    let (x, y, w, h) = fit_rect(image.dimensions(), size);
    let scaled = imageops::resize(image, w, h, imageops::FilterType::CatmullRom);
    let stride = size.0 as usize * 4;
    let mut data = vec![0; stride * size.1 as usize];
    for (row, pixels) in scaled.rows().enumerate() {
        let at = (y as usize + row) * stride + x as usize * 4;
        for (out, p) in data[at..].as_chunks_mut::<4>().0.iter_mut().zip(pixels) {
            out[..3].copy_from_slice(&p.0);
        }
    }
    VideoFrame {
        host_ts: 0,
        width: size.0,
        height: size.1,
        format: PixelFormat::Rgbx,
        planes: vec![Plane {
            data: data.into(),
            stride,
        }],
    }
}

/// Draws the image `src` into a new video at `dst`, `STILL_LEN` long,
/// telling `progress` how far it is (0.0–1.0), and stopping with an error
/// once `cancel` is set. The file is the caller's to remove then.
pub(crate) fn render(
    src: &Path,
    dst: &Path,
    size: (u32, u32),
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> anyhow::Result<()> {
    let frame = draw(&read(src)?, size);
    // Made here, never through a link already there.
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)?;
    let mut writer = VideoWriter::create_still(dst, size.0, size.1)?;
    let first_shown = (STILL_MAX - STILL_SHOWN) / EVERY;
    for i in 0..STILL_LEN / EVERY {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        let keyframe = i % KEYFRAMES == 0 || i == first_shown;
        writer.write(&frame, i * EVERY, keyframe)?;
        progress(((i + 1) * EVERY) as f64 / STILL_LEN as f64);
    }
    writer.finish(STILL_LEN)?;
    fs::File::open(dst)?.sync_all()?;
    if fs::metadata(dst)?.len() == 0 {
        return Err(anyhow!("nothing was written"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_are_drawn_at_the_frames_size_as_encoders_take_it() {
        assert_eq!(drawn_size((1920, 1080)), (1920, 1080));
        assert_eq!(drawn_size((1281, 721)), (1280, 720));
        assert_eq!(drawn_size((5120, 2880)), (4096, 2304));
        assert_eq!(drawn_size((1080, 7680)), (576, 4096));
    }
}
