//! Images added as clips.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use common::*;
use image::{ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use visor_core::{Project, Range, TrackKind};
use visor_media::decode::VideoReader;
use visor_media::import::{new_recording, prepare};
use visor_media::{ExportFormat, ExportOptions, export};

const S: u64 = 1_000_000;

fn add(dir: &Path, project: &mut Project, paths: &[PathBuf], place: Option<u64>) -> Vec<u64> {
    let prepared = prepare(dir, project, paths).unwrap();
    prepared
        .copy(dir, &mut |_| {}, &AtomicBool::new(false))
        .unwrap();
    project.add_all(prepared.additions, place)
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// White on the left, black on the right.
fn halves(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, _| Rgb([if x < w / 2 { 255 } else { 0 }; 3]))
}

/// A JPEG that says it's to be turned clockwise by 90° (a phone's).
fn write_turned_jpeg(path: &Path, image: &RgbImage) {
    let mut jpeg = std::io::Cursor::new(Vec::new());
    image.write_to(&mut jpeg, ImageFormat::Jpeg).unwrap();
    let jpeg = jpeg.into_inner();
    let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01".to_vec();
    // Orientation (0x0112), a short, one of them: 6.
    exif.extend(b"\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0");
    let mut out = jpeg[..2].to_vec();
    out.extend([0xff, 0xe1]);
    out.extend((exif.len() as u16 + 2).to_be_bytes());
    out.extend(exif);
    out.extend(&jpeg[2..]);
    std::fs::write(path, out).unwrap();
}

/// The luma at points (as fractions) of the frame shown at `t`.
fn lumas(reader: &mut VideoReader, t: u64, points: &[(f64, f64)]) -> Vec<u8> {
    reader.seek(t).unwrap();
    let (_, f) = reader.frame_at(t).unwrap().unwrap();
    points
        .iter()
        .map(|(x, y)| {
            let (px, py) = (x * f64::from(f.width()), y * f64::from(f.height()));
            f.data(0)[py as usize * f.stride(0) + px as usize]
        })
        .collect()
}

fn open(path: &Path) -> VideoReader {
    let target = (ffmpeg_next::format::Pixel::YUV420P, 640, 360);
    VideoReader::open(path, Some(target)).unwrap()
}

fn close(got: &[u8], want: &[u8]) -> bool {
    got.iter().zip(want).all(|(a, b)| a.abs_diff(*b) < 12)
}

#[test]
fn images_are_clips_that_fit_the_frame_and_export_where_they_play() {
    let (dir, mut project) = project("stills", 2);
    project.camera_overlay.visible = false;
    let from = temp_dir("stills-from");
    // Square: bars left and right. Transparent at the bottom.
    let logo = from.join("Logo.PNG");
    RgbaImage::from_fn(200, 200, |_, y| {
        Rgba([255, 255, 255, if y < 100 { 255 } else { 0 }])
    })
    .save_with_format(&logo, ImageFormat::Png)
    .unwrap();
    // Held upright: its left half is the top once turned.
    let photo = from.join("photo.jpeg");
    write_turned_jpeg(&photo, &halves(160, 90));
    let title = from.join("title.webp");
    halves(1280, 720).save(&title).unwrap();
    let video = from.join("v.mp4");
    write_video(&video, 640, 360, FPS, 128);

    // At the playhead, with a video among them.
    let starts = add(
        &dir,
        &mut project,
        &[logo, photo, video, title],
        Some(30 * FRAME_US),
    );
    std::fs::remove_dir_all(&from).unwrap();
    assert_eq!(project.stills().len(), 3);
    assert!(starts.windows(2).all(|w| w[0] < w[1]));
    let clips: Vec<u64> = project
        .edit
        .ranges()
        .iter()
        .map(|r| (r.len() + 50_000) / 100_000)
        .collect();
    assert_eq!(clips, [10, 30, 30, 10, 30, 10]);
    assert!(project.removed().is_empty());
    for take in &project.takes {
        let screen = take.tracks.screen.as_ref().unwrap();
        assert!(dir.join(&screen.file).is_file());
        // The same picture for two minutes takes little room.
        if take.still {
            assert!(take.tracks.mic.is_none());
            let len = dir.join(&screen.file).metadata().unwrap().len();
            assert!(len < 1_500_000, "{len} bytes");
        }
    }
    project.save(&dir).unwrap();
    assert_eq!(Project::load(&dir).unwrap(), project);

    let out = dir.join("out.mp4");
    export(
        &dir,
        &project,
        &out,
        &ExportOptions::new(ExportFormat::Mp4),
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    let mut reader = open(&out);
    assert!(reader.duration().abs_diff(12 * S) < 100_000);
    let points = [(0.5, 0.25), (0.5, 0.75), (0.1, 0.25), (0.9, 0.25)];
    for t in [S + 100_000, 3 * S, 4 * S - 100_000] {
        let logo = lumas(&mut reader, t, &points);
        assert!(close(&logo, &[235, 16, 16, 16]), "logo {t} {logo:?}");
    }
    let photo = lumas(&mut reader, 5 * S, &points);
    assert!(close(&photo, &[235, 16, 16, 16]), "photo {photo:?}");
    let title = lumas(
        &mut reader,
        9 * S,
        &[(0.1, 0.1), (0.4, 0.9), (0.6, 0.1), (0.9, 0.9)],
    );
    assert!(close(&title, &[235, 235, 16, 16]), "title {title:?}");
    let after = lumas(&mut reader, 11 * S + FRAME_US / 2, &points);
    assert!(close(&after, &[luma(30); 4]), "after {after:?}");

    // Silent over the images, and the sound goes on after them.
    let parts = [visor_core::Part {
        start: 0,
        end: 12 * S,
        file: Some("out.mp4".into()),
        offset: 0,
    }];
    let peaks = visor_media::preview::waveform(&dir, &[parts.to_vec()], 12 * S, 120).unwrap();
    let loud = |a: usize, b: usize| peaks[a..b].iter().all(|&p| p > 0.1);
    let silent = |a: usize, b: usize| peaks[a..b].iter().all(|&p| p < 0.02);
    assert!(loud(1, 9) && silent(12, 68), "{peaks:?}");
    assert!(silent(82, 108) && loud(112, 118), "{peaks:?}");
    cleanup(&dir);
}

#[test]
fn an_image_shows_the_same_wherever_it_is_looked_at() {
    let (dir, mut project) = project("stills-seek", 1);
    let from = temp_dir("stills-seek-from");
    let title = from.join("title.png");
    halves(640, 360).save(&title).unwrap();
    let at = add(&dir, &mut project, &[title], None)[0];
    let still = project.stills()[0];
    assert_eq!(still, Range(at, at + visor_core::still::STILL_LEN));
    let parts = project.parts(TrackKind::Screen);
    let target = (ffmpeg_next::format::Pixel::YUV420P, 640, 360);
    let mut reader = VideoReader::open_parts(&dir, &parts, Some(target)).unwrap();
    for t in [
        still.0,
        still.0 + 30 * S,
        project.edit.ranges()[1].0,
        project.edit.ranges()[1].1 - 1,
        still.1 - 1,
    ] {
        let got = lumas(&mut reader, t, &[(0.2, 0.5), (0.8, 0.5)]);
        assert!(close(&got, &[235, 16]), "{t}: {got:?}");
    }
    let thumbs = visor_media::preview::thumbnails_at(&dir, &parts, &[still.0 + S, 0], 90).unwrap();
    assert_eq!(thumbs.len(), 2);
    let f = &thumbs[0].1;
    assert_eq!((f.width, f.height), (160, 90));
    assert!(f.rgba[4 * 20] > 235 && f.rgba[4 * 140] < 20);
    cleanup(&dir);
    cleanup(&from);
}

#[test]
fn an_unreadable_image_is_refused_and_leaves_nothing() {
    let (dir, project) = project("stills-bad", 1);
    let from = temp_dir("stills-bad-from");
    let good = from.join("good.png");
    halves(320, 180).save(&good).unwrap();
    let text = from.join("notes.png");
    std::fs::write(&text, "not an image").unwrap();
    let short = from.join("short.png");
    let bytes = std::fs::read(&good).unwrap();
    std::fs::write(&short, &bytes[..bytes.len() / 2]).unwrap();
    let heic = from.join("photo.heic");
    std::fs::write(&heic, "x").unwrap();
    let before = files(&dir);
    let refused = |path: &Path| {
        let e = prepare(&dir, &project, &[good.clone(), path.to_path_buf()]).unwrap_err();
        assert_eq!(files(&dir), before);
        format!("{e:#}")
    };
    for bad in [&text, &short] {
        let e = refused(bad);
        assert!(e.contains("can't read this image"), "{e}");
        assert!(
            e.contains(bad.file_name().unwrap().to_str().unwrap()),
            "{e}"
        );
    }
    let e = refused(&heic);
    assert!(e.contains("PNG, JPEG and WebP"), "{e}");

    // Cancelled, or gone before it's copied: nothing either.
    let prepared = prepare(&dir, &project, std::slice::from_ref(&good)).unwrap();
    let cancel = AtomicBool::new(false);
    let stop = &mut |p| cancel.store(p > 0.0, Ordering::Relaxed);
    assert!(prepared.copy(&dir, stop, &cancel).is_err());
    assert_eq!(files(&dir), before);
    let prepared = prepare(&dir, &project, std::slice::from_ref(&good)).unwrap();
    std::fs::remove_file(&good).unwrap();
    let copied = prepared.copy(&dir, &mut |_| {}, &AtomicBool::new(false));
    assert!(copied.is_err());
    assert_eq!(files(&dir), before);
    cleanup(&dir);
    cleanup(&from);
}

#[test]
fn a_new_recording_starts_from_videos_not_images() {
    let root = temp_dir("stills-new");
    let title = root.join("title.png");
    halves(320, 180).save(&title).unwrap();
    let before = files(&root);
    let e = new_recording(&root, &[title], None, &mut |_| {}, &AtomicBool::new(false));
    let e = format!("{:#}", e.unwrap_err());
    assert!(e.contains("title.png is an image"), "{e}");
    assert_eq!(files(&root), before);
    cleanup(&root);
}

#[test]
fn a_recording_brings_its_images_as_images() {
    let (theirs_dir, mut theirs) = project("stills-theirs", 1);
    let title = theirs_dir.join("title.png");
    halves(640, 360).save(&title).unwrap();
    add(&theirs_dir, &mut theirs, &[title], None);
    theirs.save(&theirs_dir).unwrap();
    let (dir, mut project) = project("stills-into", 1);
    add(&dir, &mut project, std::slice::from_ref(&theirs_dir), None);
    assert_eq!(project.stills().len(), 1);
    assert!(project.removed().is_empty());
    assert_eq!(project.recorded_len(), project.edit.duration());
    cleanup(&dir);
    cleanup(&theirs_dir);
}

#[test]
fn an_image_isnt_dead_time() {
    let dead = |dir: &Path, project: &Project| {
        visor_media::dead_time::find(dir, project, 2 * S, &AtomicBool::new(false)).unwrap()
    };
    let (dir, mut project) = checkerboard_project("stills-dead", 640, 360, 4);
    // A plain picture: fine checkers shimmer in x264, which isn't still.
    write_halves(&dir.join("screen.mp4"), 640, 360, 4 * FPS);
    let recorded = dead(&dir, &project);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    let title = dir.join("title.png");
    halves(640, 360).save(&title).unwrap();
    add(&dir, &mut project, &[title], None);
    let found = dead(&dir, &project);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].1 <= project.edit.ranges()[0].1, "{found:?}");
    cleanup(&dir);
}
