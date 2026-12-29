//! The speech models: files Visor doesn't come with, as they're large.
//!
//! They come from Hugging Face, where whisper.cpp's authors publish them,
//! each from a fixed revision and used only if it's the very file its
//! SHA-256 below is of. Only a request for the file is sent. A download that
//! breaks off goes on where it stopped the next time.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, bail};
use ring::digest;
use ureq::tls::{RootCerts, TlsConfig};

/// What transcribes: the larger, the fewer mistakes, and the slower.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Model {
    #[default]
    Small,
    Accurate,
}

/// A file to download.
#[derive(Clone, Copy)]
struct Remote {
    name: &'static str,
    url: &'static str,
    size: u64,
    sha256: &'static str,
}

const SMALL: Remote = Remote {
    name: "ggml-small-q5_1.bin",
    url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small-q5_1.bin",
    size: 190_085_487,
    sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
};
const ACCURATE: Remote = Remote {
    name: "ggml-large-v3-turbo-q5_0.bin",
    url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-large-v3-turbo-q5_0.bin",
    size: 574_041_195,
    sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
};
/// Tells speech from other sound. Both models need it.
const FILTER: Remote = Remote {
    name: "ggml-silero-v5.1.2.bin",
    url: "https://huggingface.co/ggml-org/whisper-vad/resolve/9ffd54a1e1ee413ddf265af9913beaf518d1639b/ggml-silero-v5.1.2.bin",
    size: 885_098,
    sha256: "29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf",
};

impl Remote {
    fn is_in(&self, dir: &Path) -> bool {
        fs::metadata(dir.join(self.name)).is_ok_and(|m| m.is_file() && m.len() == self.size)
    }

    fn part(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.part", self.name))
    }
}

impl Model {
    pub const ALL: [Self; 2] = [Self::Small, Self::Accurate];

    fn remote(self) -> Remote {
        match self {
            Self::Small => SMALL,
            Self::Accurate => ACCURATE,
        }
    }

    pub(crate) fn path(self, dir: &Path) -> PathBuf {
        dir.join(self.remote().name)
    }

    /// Whether it's in `dir`, ready to use.
    pub fn is_ready(self, dir: &Path) -> bool {
        self.remote().is_in(dir) && FILTER.is_in(dir)
    }

    /// How much there is to download, in bytes.
    pub fn size(self) -> u64 {
        self.remote().size + FILTER.size
    }

    /// Downloads what of it isn't in `dir` yet. `progress` goes from 0 to 1.
    /// Fails soon after `cancel` is set, leaving nothing half done.
    pub fn download(
        self,
        dir: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> anyhow::Result<()> {
        download(dir, &[self.remote(), FILTER], cancel, progress)
    }

    /// Deletes it from `dir`, and what both models need with the last one.
    pub fn delete(self, dir: &Path) -> io::Result<()> {
        let mut files = vec![self.remote()];
        if !Self::ALL
            .iter()
            .any(|&m| m != self && m.remote().is_in(dir))
        {
            files.push(FILTER);
        }
        for f in files {
            for path in [dir.join(f.name), f.part(dir)] {
                match fs::remove_file(path) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn speech_filter(dir: &Path) -> PathBuf {
    dir.join(FILTER.name)
}

fn download(
    dir: &Path,
    files: &[Remote],
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> anyhow::Result<()> {
    fs::create_dir_all(dir).context("could not make a folder for the speech model")?;
    // Deprecated for lacking post-quantum key exchange, which a public file
    // checked by its hash doesn't need; the other provider is a large build.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let tls = TlsConfig::builder()
        // The system's certificates, so it works where Visor's updates do.
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(Arc::new(provider))
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .user_agent("Visor")
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into();
    let total: u64 = files.iter().map(|f| f.size).sum();
    let mut before = 0;
    for f in files {
        if !f.is_in(dir) {
            fetch(&agent, dir, f, cancel, &mut |done| {
                progress((before + done) as f32 / total as f32);
            })?;
        }
        before += f.size;
        progress(before as f32 / total as f32);
    }
    Ok(())
}

fn fetch(
    agent: &ureq::Agent,
    dir: &Path,
    file: &Remote,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> anyhow::Result<()> {
    let part = file.part(dir);
    let result = fetch_part(agent, &part, file, cancel, progress);
    if cancel.load(Ordering::Relaxed) {
        let _ = fs::remove_file(&part);
        bail!("cancelled");
    }
    result?;
    fs::rename(&part, dir.join(file.name)).context("could not save the speech model")
}

fn fetch_part(
    agent: &ureq::Agent,
    part: &Path,
    file: &Remote,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> anyhow::Result<()> {
    let saving = "could not save the speech model";
    let mut out = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(part)
        .context(saving)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0; 256 * 1024];
    // What an earlier download got.
    let mut done = 0;
    loop {
        let n = out.read(&mut buf).context(saving)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        done += n as u64;
    }
    if done < file.size {
        let mut request = agent.get(file.url);
        if done > 0 {
            request = request.header("Range", format!("bytes={done}-"));
        }
        let mut response = request
            .call()
            .context("could not download the speech model: check the internet connection")?;
        // Without 206 it's the file from its start.
        if done > 0 && response.status() != 206 {
            out.set_len(0).context(saving)?;
            io::Seek::rewind(&mut out).context(saving)?;
            hash = digest::Context::new(&digest::SHA256);
            done = 0;
        }
        let mut body = response.body_mut().as_reader();
        while done <= file.size {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            let n = body.read(&mut buf).context(
                "the download broke off: check the internet connection. The next try goes on from here",
            )?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).context(saving)?;
            hash.update(&buf[..n]);
            done += n as u64;
            progress(done.min(file.size));
        }
        if done < file.size {
            bail!("the download broke off: the next try goes on from here");
        }
    }
    let sum: String = hash
        .finish()
        .as_ref()
        .iter()
        .fold(String::new(), |s, b| s + &format!("{b:02x}"));
    if done != file.size || sum != file.sha256 {
        drop(out);
        let _ = fs::remove_file(part);
        bail!("the downloaded speech model isn't the expected file, so it was deleted");
    }
    out.sync_all().context(saving)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    use super::*;

    /// A server on this computer that answers one request for each of
    /// `answers`, and gives back the requests.
    fn serve(answers: Vec<Vec<u8>>) -> (&'static str, JoinHandle<Vec<String>>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model.bin", server.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for answer in answers {
                let (mut to, _) = server.accept().unwrap();
                let mut request = String::new();
                for line in BufReader::new(&to).lines() {
                    let line = line.unwrap();
                    if line.is_empty() {
                        break;
                    }
                    request += &(line.to_lowercase() + "\n");
                }
                requests.push(request);
                let _ = to.write_all(&answer);
            }
            requests
        });
        (Box::leak(url.into_boxed_str()), thread)
    }

    fn answer(status: &str, len: usize, body: &[u8]) -> Vec<u8> {
        let head =
            format!("HTTP/1.1 {status}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n");
        [head.as_bytes(), body].concat()
    }

    const BODY: &[u8] = b"hello, this is a model";

    fn remote(url: &'static str) -> Remote {
        Remote {
            name: "model.bin",
            url,
            size: BODY.len() as u64,
            sha256: "915e7a0ec2e07c3a89075798b5531853d8f508999cd4dc2db81bd2d5baa676ba",
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("visor-speech-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn get(dir: &Path, file: Remote) -> (anyhow::Result<()>, Vec<f32>) {
        let mut seen = Vec::new();
        let result = download(dir, &[file], &AtomicBool::new(false), &mut |p| seen.push(p));
        (result, seen)
    }

    #[test]
    fn a_download_is_kept_once_its_the_right_file() {
        let dir = temp_dir("whole");
        let (url, server) = serve(vec![answer("200 OK", BODY.len(), BODY)]);
        let (result, seen) = get(&dir, remote(url));
        result.unwrap();
        assert_eq!(fs::read(dir.join("model.bin")).unwrap(), BODY);
        assert!(!dir.join("model.bin.part").exists());
        assert_eq!(seen.last(), Some(&1.0));
        // Nothing about the user or their computer goes with it.
        let request = &server.join().unwrap()[0];
        assert!(request.contains("user-agent: visor\n"), "{request}");
        assert!(!request.contains("cookie") && !request.contains("range"));
        // And it isn't downloaded twice: the server is gone.
        get(&dir, remote(url)).0.unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_changed_file_is_refused_and_deleted() {
        let dir = temp_dir("changed");
        let mut other = BODY.to_vec();
        other[3] ^= 1;
        let longer = [BODY, b"and more"].concat();
        let (url, _server) = serve(vec![
            answer("200 OK", other.len(), &other),
            answer("200 OK", longer.len(), &longer),
        ]);
        for _ in 0..2 {
            let e = get(&dir, remote(url)).0.unwrap_err();
            assert!(e.to_string().contains("isn't the expected file"), "{e}");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_download_that_breaks_off_goes_on_from_there() {
        let dir = temp_dir("resume");
        let (url, server) = serve(vec![
            answer("200 OK", BODY.len(), &BODY[..9]),
            answer("206 Partial Content", BODY.len() - 9, &BODY[9..]),
        ]);
        let e = get(&dir, remote(url)).0.unwrap_err();
        assert!(e.to_string().contains("broke off"), "{e}");
        assert!(!dir.join("model.bin").exists());
        get(&dir, remote(url)).0.unwrap();
        assert_eq!(fs::read(dir.join("model.bin")).unwrap(), BODY);
        assert!(server.join().unwrap()[1].contains("range: bytes=9-"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_server_that_cant_go_on_from_there_sends_it_all_again() {
        let dir = temp_dir("again");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("model.bin.part"), b"hello").unwrap();
        let (url, _server) = serve(vec![answer("200 OK", BODY.len(), BODY)]);
        get(&dir, remote(url)).0.unwrap();
        assert_eq!(fs::read(dir.join("model.bin")).unwrap(), BODY);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn offline_says_to_check_the_connection() {
        let dir = temp_dir("offline");
        // Nothing listens there.
        let e = get(&dir, remote("http://127.0.0.1:9/model.bin"))
            .0
            .unwrap_err();
        assert!(e.to_string().contains("internet connection"), "{e}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelling_leaves_nothing() {
        let dir = temp_dir("cancel");
        let (url, _server) = serve(vec![answer("200 OK", BODY.len(), &BODY[..5])]);
        let cancel = AtomicBool::new(false);
        let e = download(&dir, &[remote(url)], &cancel, &mut |_| {
            cancel.store(true, Ordering::Relaxed);
        });
        assert_eq!(e.unwrap_err().to_string(), "cancelled");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deleting_a_model_keeps_what_the_other_needs() {
        let dir = temp_dir("delete");
        fs::create_dir_all(&dir).unwrap();
        for f in [SMALL, ACCURATE, FILTER] {
            File::create(dir.join(f.name))
                .unwrap()
                .set_len(f.size)
                .unwrap();
        }
        assert!(Model::Small.is_ready(&dir) && Model::Accurate.is_ready(&dir));
        Model::Small.delete(&dir).unwrap();
        assert!(!Model::Small.is_ready(&dir) && Model::Accurate.is_ready(&dir));
        Model::Accurate.delete(&dir).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }
}
