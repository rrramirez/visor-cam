//! Images added as clips.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use common::*;
use image::{ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use visor_core::{Blur, Project, Range, TrackKind};
use visor_media::decode::VideoReader;
use visor_media::import::{new_recording, prepare};
use visor_media::player::Player;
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
        speed: visor_core::Speed::NORMAL,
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

/// Two seconds recorded, then an image of small squares, like text, whole
/// picture blurred over `blur`, from where the image starts showing.
fn squares(name: &str, blur: Range) -> (PathBuf, Project) {
    let (dir, mut project) = project(name, 2);
    project.camera_overlay.visible = false;
    project.tracks.mic = None;
    project.tracks.system = None;
    let path = dir.join("squares.png");
    RgbImage::from_fn(640, 360, |x, y| {
        Rgb([if (x / 4 + y / 4) % 2 == 0 { 255 } else { 0 }; 3])
    })
    .save(&path)
    .unwrap();
    add(&dir, &mut project, &[path], None);
    let shown = project.edit.ranges()[1].0;
    project.blurs = vec![Blur {
        start_us: shown + blur.0,
        end_us: shown + blur.1,
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    }];
    (dir, project)
}

/// Whether the export of `project` is blurred at each of its frames, from
/// where its second clip starts.
fn blurred_when_exported(dir: &Path, project: &Project) -> Vec<(u64, bool)> {
    let out = dir.join("out.mp4");
    export(
        dir,
        project,
        &out,
        &ExportOptions::new(ExportFormat::Mp4),
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    let mut reader = open(&out);
    let mut frames = Vec::new();
    while let Some((t, f)) = reader.next_frame().unwrap() {
        let row = &f.data(0)[f.stride(0) * 180..][40..600];
        let (low, high) = (row.iter().min().unwrap(), row.iter().max().unwrap());
        if t >= 2 * S {
            frames.push((t - 2 * S, high - low < 60));
        }
    }
    frames
}

/// Likewise the preview, at times `at` in the recording.
fn blurred_in_preview(dir: &Path, project: &Project, at: &[u64]) -> Vec<bool> {
    let mut player = Player::open(dir, project, (640, 360), 120).unwrap();
    let mut last = None;
    at.iter()
        .map(|&t| {
            player.preview(t);
            let started = std::time::Instant::now();
            while !player.is_idle() {
                assert!(started.elapsed().as_secs() < 10, "no frame at {t}");
                if let Some((Some(f), _)) = player.take_frames() {
                    last = Some(f);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let f = last.as_ref().unwrap();
            let row = &f.rgba[f.width as usize * 4 * 180..][160..2400];
            let reds = row.iter().step_by(4);
            reds.clone().max().unwrap() - reds.min().unwrap() < 60
        })
        .collect()
}

#[test]
fn an_image_is_as_sharp_when_it_shows_as_at_first() {
    let (dir, project) = squares("stills-sharp", Range(0, S));
    let file = &project.takes[0].tracks.screen.as_ref().unwrap().file;
    let mut reader = open(&dir.join(file));
    while let Some((t, f)) = reader.next_frame().unwrap() {
        let row = &f.data(0)[f.stride(0) * 180..][40..600];
        let (low, high) = (row.iter().min().unwrap(), row.iter().max().unwrap());
        assert!(high - low > 150, "{low}–{high} at {t}");
    }
    cleanup(&dir);
}

#[test]
fn a_blur_over_part_of_an_image_starts_and_ends_when_it_says() {
    let (from, to) = (700_000, 1_400_000);
    let (dir, project) = squares("stills-part", Range(from, to));
    let frames = blurred_when_exported(&dir, &project);
    assert!(frames.len() > 85, "{}", frames.len());
    // To within a frame: never late, nor gone early.
    for (t, blurred) in frames {
        if t >= from && t < to {
            assert!(blurred, "unblurred at {t}");
        } else if t + 2 * FRAME_US < from || t > to + FRAME_US {
            assert!(!blurred, "blurred at {t}");
        }
    }
    let shown = project.edit.ranges()[1].0;
    let at = [from - 50_000, from, to - 1, to + 50_000].map(|t| shown + t);
    let preview = blurred_in_preview(&dir, &project, &at);
    assert_eq!(preview, [false, true, true, false]);
    cleanup(&dir);
}

#[test]
fn an_image_blurred_whole_stays_so_when_it_shows_for_longer() {
    let (dir, mut project) = squares("stills-longer", Range(0, 3 * S));
    let clip = project.edit.ranges()[1];
    for (end, t) in [(true, clip.1 + S), (false, clip.0 - S)] {
        let after = project.with_clip_edge_moved(1, end, t).unwrap();
        project.blurs = project.carried_blurs(&after);
        project.edit = after;
    }
    let frames = blurred_when_exported(&dir, &project);
    assert!(frames.len() > 145, "{}", frames.len());
    assert!(frames.iter().all(|f| f.1), "{frames:?}");
    let at = [clip.0 - S, clip.0, clip.1, clip.1 + S - 1];
    assert_eq!(blurred_in_preview(&dir, &project, &at), [true; 4]);
    cleanup(&dir);
}

#[test]
fn an_image_doesnt_hide_the_pauses_in_a_noisy_recording() {
    let (dir, mut project) = checkerboard_project("stills-noise", 640, 360, 10);
    write_halves(&dir.join("screen.mp4"), 640, 360, 10 * FPS);
    // Talking for 3 s, then only the room's steady noise.
    let mic = dir.join("mic.m4a");
    write_tone_with(&mic, 10 * S, |t| if t < 3 * S { 0.5 } else { 0.02 });
    project.tracks.mic = Some(visor_core::Track {
        file: "mic.m4a".into(),
        ..Default::default()
    });
    let title = dir.join("title.png");
    halves(640, 360).save(&title).unwrap();
    let find = |project: &Project| {
        visor_media::dead_time::find(&dir, project, 2 * S, &AtomicBool::new(false)).unwrap()
    };
    let before = find(&project);
    assert_eq!(before.len(), 1, "{before:?}");
    assert!(before[0].0 > 3 * S, "{before:?}");
    add(&dir, &mut project, &[title], None);
    let after = find(&project);
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(after[0].0, before[0].0);
    assert!(after[0].1 > 9 * S && after[0].1 <= 10 * S, "{after:?}");
    cleanup(&dir);
}
