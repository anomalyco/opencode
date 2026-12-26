//! The voice models: what they are, where they live, and fetching them once the user agreed.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// Small enough to ship with the program, so only the large models are ever downloaded. MIT.
const VAD: &[u8] = include_bytes!("../assets/silero_vad.onnx");

struct File {
    /// Path inside the models folder.
    name: &'static str,
    /// Pinned to a revision where the host has them; the hash is checked either way.
    url: &'static str,
    bytes: u64,
    sha256: &'static str,
}

/// NVIDIA Parakeet TDT 110M, English, CC-BY-4.0. Its int8 export is published only as an archive.
const STT: File = File {
    name: "stt/archive.tar.bz2",
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet_tdt_transducer_110m-en-36000-int8.tar.bz2",
    bytes: 108_035_095,
    sha256: "f628312e9fdf8686374cb01a69425c41732529d540860311f16f37cbc32cfe9b",
};

/// What is used of that archive, as it lies in `stt/`.
const STT_FILES: [(&str, u64); 4] = [
    ("encoder.int8.onnx", 131_113_202),
    ("decoder.int8.onnx", 3_955_863),
    ("joiner.int8.onnx", 1_411_403),
    ("tokens.txt", 9_953),
];

macro_rules! tts {
    ($file:literal) => {
        concat!("https://huggingface.co/csukuangfj2/sherpa-onnx-pocket-tts-int8-2026-01-26/resolve/4145e1e8ec6c81dc73a28641c6ab031ab57ea5b3/", $file)
    };
}

/// Kyutai Pocket TTS, CC-BY-4.0, and the CC0 recording whose voice it takes on.
const TTS: [File; 8] = [
    File {
        name: "tts/lm_flow.int8.onnx",
        url: tts!("lm_flow.int8.onnx"),
        bytes: 9_962_530,
        sha256: "8d627d235c44a597da908e1085ebe241cbbe358964c502c5a5063d18851a5529",
    },
    File {
        name: "tts/lm_main.int8.onnx",
        url: tts!("lm_main.int8.onnx"),
        bytes: 76_341_079,
        sha256: "bfc0c7e7e3d72864fa3bb2ee499f62f21ddc1474b885f5f3ca570f8be73e787e",
    },
    File {
        name: "tts/encoder.onnx",
        url: tts!("encoder.onnx"),
        bytes: 72_713_165,
        sha256: "e8f2f6d301ffb96e398b138a7dc6d3038622d236044636b73d920bab85890260",
    },
    File {
        name: "tts/decoder.int8.onnx",
        url: tts!("decoder.int8.onnx"),
        bytes: 22_693_618,
        sha256: "12b0857402d31aead94df19d6783b4350d1f740e811f3a3202c70ad89ae11eea",
    },
    File {
        name: "tts/text_conditioner.onnx",
        url: tts!("text_conditioner.onnx"),
        bytes: 16_388_343,
        sha256: "0b84e837d7bfaf2c896627b03e3f080320309f37f4fc7df7698c644f7ba5e6b1",
    },
    File {
        name: "tts/vocab.json",
        url: tts!("vocab.json"),
        bytes: 69_478,
        sha256: "6fb646346cf931016f70c4921aab0900ce7a304b893cb02135c74e294abfea01",
    },
    File {
        name: "tts/token_scores.json",
        url: tts!("token_scores.json"),
        bytes: 123_616,
        sha256: "5be2f278caf9b9800741f0fd82bff677f4943ec764c356f907213434b622d958",
    },
    File {
        name: "tts/voice.wav",
        url: "https://huggingface.co/kyutai/tts-voices/resolve/323332d33f997de8394f24a193e1a76df720e01a/voice-zero/caro_davy.wav",
        bytes: 743_528,
        sha256: "40c692c005a0268a7a5b6ebae348077d3dca6a86eb6b12bd36e343bbcd71b5f6",
    },
];

pub struct Models {
    dir: PathBuf,
}

impl Default for Models {
    fn default() -> Self {
        Self { dir: default_dir() }
    }
}

impl Models {
    pub fn path(&self, name: &str) -> String {
        self.dir.join(name).to_string_lossy().into_owned()
    }

    /// What is still to be downloaded. Zero means a call can start.
    pub fn missing_bytes(&self) -> u64 {
        self.missing().map(|file| file.bytes).sum()
    }

    fn missing(&self) -> impl Iterator<Item = &'static File> {
        // Files get their final name only after the hash was checked, so the size is enough here.
        let has = |name: &str, bytes| std::fs::metadata(self.dir.join(name)).is_ok_and(|meta| meta.len() == bytes);
        let stt = !STT_FILES.iter().all(|(name, bytes)| has(&format!("stt/{name}"), *bytes));
        stt.then_some(&STT).into_iter().chain(TTS.iter().filter(move |file| !has(file.name, file.bytes)))
    }

    /// The path of the voice activity model, written out from the program when needed.
    pub fn vad(&self) -> Result<String, String> {
        let path = self.dir.join("silero_vad.onnx");
        if !std::fs::metadata(&path).is_ok_and(|meta| meta.len() == VAD.len() as u64) {
            std::fs::write(&path, VAD).map_err(|error| format!("could not write {}: {error}", path.display()))?;
        }
        Ok(path.to_string_lossy().into_owned())
    }

    /// Downloads what is missing. `progress` gets the bytes done and in total.
    pub fn download(&self, mut progress: impl FnMut(u64, u64)) -> Result<(), String> {
        let total = self.missing_bytes();
        let mut done = 0;
        for file in self.missing() {
            self.fetch(file, |bytes| {
                done += bytes;
                progress(done, total);
            })?;
            if file.name == STT.name {
                self.unpack().map_err(|error| format!("could not unpack {}: {error}", file.name))?;
            }
        }
        Ok(())
    }

    /// Deletes only what this program put there.
    pub fn remove(&self) -> Result<(), String> {
        let gone = |result: std::io::Result<()>| match result {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("could not delete the voice models: {error}"))
            }
            _ => Ok(()),
        };
        for file in [&STT].into_iter().chain(&TTS) {
            let path = self.dir.join(file.name);
            gone(std::fs::remove_file(path.with_extension("part")))?;
            gone(std::fs::remove_file(path))?;
        }
        for (name, _) in STT_FILES {
            gone(std::fs::remove_file(self.dir.join("stt").join(name)))?;
        }
        gone(std::fs::remove_file(self.dir.join("silero_vad.onnx")))?;
        // They stay if something else is in them.
        for dir in ["stt", "tts"] {
            let _ = std::fs::remove_dir(self.dir.join(dir));
        }
        Ok(())
    }

    fn fetch(&self, file: &File, mut got: impl FnMut(u64)) -> Result<(), String> {
        let path = self.dir.join(file.name);
        let part = path.with_extension("part");
        let disk = |error: std::io::Error| format!("could not write {}: {error}", part.display());
        std::fs::create_dir_all(path.parent().unwrap_or(&self.dir)).map_err(disk)?;
        // A second OpenCode must not write into the same file. The lock ends with this process.
        let mut out = std::fs::File::options().create(true).write(true).truncate(false).open(&part).map_err(disk)?;
        out.try_lock().map_err(|_| "The voice models are already being downloaded.".to_string())?;
        out.set_len(0).map_err(disk)?;
        let agent = ureq::Agent::config_builder()
            .tls_config(crate::server::system_trust())
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_per_read(Some(Duration::from_secs(60)))
            .build()
            .new_agent();
        let response =
            agent.get(file.url).call().map_err(|error| format!("could not download {}: {error}", file.name))?;
        // One byte more than expected is enough to know that it is the wrong file.
        let mut body = response.into_body().into_reader().take(file.bytes + 1);
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 1 << 17];
        loop {
            let read =
                body.read(&mut buffer).map_err(|error| format!("the download of {} broke off: {error}", file.name))?;
            if read == 0 {
                break;
            }
            hash.update(&buffer[..read]);
            out.write_all(&buffer[..read]).map_err(disk)?;
            got(read as u64);
        }
        out.sync_all().map_err(disk)?;
        let sum: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        if sum != file.sha256 {
            let _ = std::fs::remove_file(&part);
            return Err(format!("{} is not the expected file; it was removed", file.name));
        }
        std::fs::rename(&part, &path).map_err(disk)
    }

    /// Takes the four model files out of the checked archive and deletes it.
    fn unpack(&self) -> std::io::Result<()> {
        let archive = self.dir.join(STT.name);
        let mut entries = tar::Archive::new(bzip2::read::BzDecoder::new(std::fs::File::open(&archive)?));
        for entry in entries.entries()? {
            let mut entry = entry?;
            let name = entry.path()?.file_name().map(PathBuf::from).unwrap_or_default();
            if STT_FILES.iter().any(|(file, _)| Path::new(file) == name) {
                entry.unpack(archive.with_file_name(name))?;
            }
        }
        std::fs::remove_file(archive)
    }
}

fn default_dir() -> PathBuf {
    let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    if let Some(dir) = var("OPENCODE_VOICE_MODELS") {
        return dir;
    }
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|home| home.join(".local/share")))
    };
    base.unwrap_or_else(std::env::temp_dir).join("opencode").join("voice")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn models(test: &str) -> Models {
        Models { dir: std::env::temp_dir().join(format!("opencode-voice-{test}-{}", std::process::id())) }
    }

    /// Serves `body` once.
    fn serve(body: Vec<u8>) -> &'static str {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap()).leak();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(&body);
        });
        url
    }

    #[test]
    fn the_archive_is_fetched_checked_and_unpacked() {
        let mut tar = tar::Builder::new(bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast()));
        for name in STT_FILES.iter().map(|(name, _)| *name).chain(["README.md"]) {
            let mut header = tar::Header::new_gnu();
            header.set_size(4);
            header.set_mode(0o644);
            tar.append_data(&mut header, format!("some-model/{name}"), &b"data"[..]).unwrap();
        }
        let body = tar.into_inner().unwrap().finish().unwrap();
        let sum: String = Sha256::digest(&body).iter().map(|byte| format!("{byte:02x}")).collect();
        let file = File { name: STT.name, bytes: body.len() as u64, sha256: sum.leak(), url: serve(body) };

        let models = models("fetch");
        let mut got = 0;
        models.fetch(&file, |bytes| got += bytes).unwrap();
        assert_eq!(got, file.bytes);
        models.unpack().unwrap();
        for (name, _) in STT_FILES {
            assert_eq!(std::fs::read(models.dir.join("stt").join(name)).unwrap(), b"data");
        }
        // Neither the archive nor what else was in it.
        assert_eq!(std::fs::read_dir(models.dir.join("stt")).unwrap().count(), STT_FILES.len());
        models.remove().unwrap();
        std::fs::remove_dir(&models.dir).unwrap();
    }

    #[test]
    fn two_downloads_do_not_share_a_file() {
        let models = models("lock");
        let part = models.dir.join(TTS[0].name).with_extension("part");
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        let other = std::fs::File::create(&part).unwrap();
        other.lock().unwrap();
        let error = models.fetch(&File { url: "http://127.0.0.1:9/", ..TTS[0] }, |_| {}).unwrap_err();
        assert!(error.contains("already being downloaded"), "{error}");
        drop(other);
        models.remove().unwrap();
        std::fs::remove_dir(&models.dir).unwrap();
    }

    #[test]
    fn a_wrong_file_is_refused_and_only_our_files_are_removed() {
        let url = serve(b"wrong".to_vec());
        let models = models("remove");
        let missing = models.missing_bytes();
        assert_eq!(missing, STT.bytes + TTS.iter().map(|file| file.bytes).sum::<u64>());

        let error = models.fetch(&File { url, ..TTS[0] }, |_| {}).unwrap_err();
        assert!(error.contains("not the expected file"), "{error}");
        assert_eq!(models.missing_bytes(), missing);
        assert!(!models.dir.join("tts/lm_flow.int8.part").exists());

        let other = models.dir.join("tts/something-else");
        std::fs::write(&other, "").unwrap();
        std::fs::metadata(models.vad().unwrap()).unwrap();
        // What a cancelled download of the archive leaves behind goes too.
        let half = models.dir.join(STT.name).with_extension("part");
        std::fs::create_dir(half.parent().unwrap()).unwrap();
        std::fs::write(&half, "half").unwrap();
        models.remove().unwrap();
        models.remove().unwrap();
        assert_eq!(std::fs::read_dir(&models.dir).unwrap().count(), 1);
        std::fs::remove_file(other).unwrap();
        models.remove().unwrap();
        std::fs::remove_dir(&models.dir).unwrap();
    }
}
