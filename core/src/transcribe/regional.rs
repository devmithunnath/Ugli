//! Regional Soniox batch transcription. Only the requested PCM interval leaves the machine.
use super::{TranscribeError as Error, TranscribeRequest, WordTiming};
use crate::time::FLICKS_PER_SECOND as FPS;
use reqwest::blocking::{Client, Response, multipart};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

type Result<T> = std::result::Result<T, Error>;

#[cfg_attr(feature = "ffi", derive(uniffi::Object))]
pub struct RegionalSpeechRequest {
    directory: String,
    region: String,
    model: String,
    request: TranscribeRequest,
    glossary: Vec<String>,
    cancelled: AtomicBool,
}
#[cfg_attr(feature = "ffi", uniffi::export)]
impl RegionalSpeechRequest {
    #[cfg_attr(feature = "ffi", uniffi::constructor)]
    pub fn new(
        directory: String,
        region: String,
        model: String,
        request: TranscribeRequest,
        glossary: Vec<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            directory,
            region,
            model,
            request,
            glossary,
            cancelled: AtomicBool::new(false),
        })
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub fn run(&self) -> Result<Vec<WordTiming>> {
        self.check()?;
        let settings = crate::settings::read_setup_settings(self.directory.clone(), "en".into())
            .map_err(|_| Error::Other)?;
        let v: Value = serde_json::from_str(&settings.settings_json).map_err(|_| Error::Other)?;
        let t = &v["transcription"];
        if t["engine"] != "soniox"
            || t["soniox"]["region"] != self.region
            || t["soniox"]["model"] != self.model
            || t["soniox"]["status"] != "connected"
        {
            return Err(Error::Other);
        }
        let (base, headers) =
            crate::settings::speech_account(&self.region).map_err(|_| Error::Other)?;
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .default_headers(headers)
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|_| Error::Other)?;
        self.run_at(&client, &base, Duration::from_secs(2))
    }
}

impl RegionalSpeechRequest {
    fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
    fn run_at(&self, client: &Client, base: &str, interval: Duration) -> Result<Vec<WordTiming>> {
        self.check()?;
        let hint = crate::settings::setup_languages()
            .into_iter()
            .find(|l| {
                l.code == self.request.locale || l.locale.as_deref() == Some(&self.request.locale)
            })
            .and_then(|l| l.soniox_hint)
            .ok_or(Error::UnsupportedLocale)?;
        let wav = excerpt(&self.request)?;
        self.check()?;
        let part = multipart::Part::bytes(wav)
            .file_name("excerpt.wav")
            .mime_str("audio/wav")
            .map_err(|_| Error::Other)?;
        let file = id(client
            .post(format!("{base}/files"))
            .multipart(multipart::Form::new().part("file", part))
            .send())?;
        let result = (|| {
            self.check()?;
            let mut options = json!({"model":self.model,"file_id":file,"language_hints":[hint],"enable_speaker_diarization":true});
            let terms: Vec<_> = self
                .glossary
                .iter()
                .filter(|s| !s.trim().is_empty() && s.len() <= 128)
                .take(128)
                .collect();
            if !terms.is_empty() {
                options["context"] = json!({"terms":terms});
            }
            let job = id(client
                .post(format!("{base}/transcriptions"))
                .json(&options)
                .send())?;
            let url = format!("{base}/transcriptions/{job}");
            let result = (|| {
                for _ in 0..300 {
                    self.check()?;
                    let state = read_json(client.get(&url).send())?;
                    match state["status"].as_str() {
                        Some("completed") => {
                            self.check()?;
                            let transcript =
                                read_json(client.get(format!("{url}/transcript")).send())?;
                            let tokens = serde_json::from_value(transcript["tokens"].clone())
                                .map_err(|_| Error::InvalidResult)?;
                            return words(tokens, &self.request, &hint);
                        }
                        Some("queued" | "processing") => thread::sleep(interval),
                        _ => return Err(Error::Other),
                    }
                }
                Err(Error::Other)
            })();
            let _ = client.delete(&url).send();
            result
        })();
        let _ = client.delete(format!("{base}/files/{file}")).send();
        self.check()?;
        result
    }
}
fn read_json(response: reqwest::Result<Response>) -> Result<Value> {
    let response = response
        .and_then(Response::error_for_status)
        .map_err(|_| Error::Other)?;
    let mut bytes = Vec::new();
    response
        .take(8_000_001)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Other)?;
    if bytes.len() > 8_000_000 {
        return Err(Error::InvalidResult);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidResult)
}
fn id(response: reqwest::Result<Response>) -> Result<String> {
    read_json(response)?["id"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        })
        .map(str::to_owned)
        .ok_or(Error::InvalidResult)
}
fn excerpt(req: &TranscribeRequest) -> Result<Vec<u8>> {
    if req.start_flicks < 0
        || req.end_flicks <= req.start_flicks
        || req.end_flicks - req.start_flicks > FPS * 600
    {
        return Err(Error::InvalidRange);
    }
    let path = Path::new(&req.audio_path);
    let info = crate::audio::wav::inspect(path).map_err(|_| Error::AudioUnreadable)?;
    let sample =
        |tick: i64| (i128::from(tick) * i128::from(info.sample_rate) / i128::from(FPS)) as u64;
    let first = sample(req.start_flicks);
    let last = sample(req.end_flicks).min(info.samples);
    let size = last
        .checked_sub(first)
        .and_then(|s| u32::try_from(s * 2).ok())
        .filter(|s| *s > 0)
        .ok_or(Error::InvalidRange)?;
    let mut out = Vec::with_capacity(44 + size as usize);
    out.extend(b"RIFF");
    out.extend((size + 36).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16_u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(info.sample_rate.to_le_bytes());
    out.extend((info.sample_rate * 2).to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    let mut file = File::open(path).map_err(|_| Error::AudioUnreadable)?;
    file.seek(SeekFrom::Start(info.data_offset + first * 2))
        .map_err(|_| Error::AudioUnreadable)?;
    out.resize(44 + size as usize, 0);
    file.read_exact(&mut out[44..])
        .map_err(|_| Error::AudioUnreadable)?;
    Ok(out)
}
#[derive(Deserialize)]
struct Token {
    text: String,
    start_ms: Option<u64>,
    end_ms: Option<u64>,
    speaker: Option<String>,
    confidence: Option<f64>,
}

fn words(tokens: Vec<Token>, r: &TranscribeRequest, lang: &str) -> Result<Vec<WordTiming>> {
    let mut result: Vec<WordTiming> = vec![];
    let cjk = matches!(lang, "ja" | "zh" | "ko");
    let tick = |ms: u64| {
        i64::try_from(i128::from(r.start_flicks) + i128::from(ms) * i128::from(FPS) / 1000)
            .map_err(|_| Error::InvalidResult)
    };
    let mut boundary = true;
    for t in tokens {
        let text = t.text.trim();
        if text.is_empty() {
            boundary = true;
            continue;
        }
        if ["<end>", "<fin>"].contains(&text) {
            continue;
        }
        let speaker = t.speaker.as_deref().and_then(|s| s.parse::<u8>().ok());
        let conf = t
            .confidence
            .filter(|c| (0.0..=1.0).contains(c))
            .map(|c| (c * 1000.).round() as u16);
        let start = t.start_ms.map(tick).transpose()?;
        let end = t.end_ms.map(tick).transpose()?.map(|v| v.min(r.end_flicks));
        let punctuation = text.chars().all(|c| !c.is_alphanumeric());
        let fragment = !boundary && !cjk && !t.text.starts_with(char::is_whitespace);
        if let Some(last) = result.last_mut()
            && (punctuation || (fragment && speaker == last.speaker))
        {
            last.text.push_str(text);
            if let Some(e) = end {
                last.end_flicks = last.end_flicks.max(e);
            }
            if let Some(c) = conf {
                last.confidence_permille =
                    Some(last.confidence_permille.map_or(c, |old| old.min(c)));
            }
        } else {
            let start = start
                .ok_or(Error::InvalidResult)?
                .max(result.last().map_or(r.start_flicks, |w| w.end_flicks));
            let end = end.ok_or(Error::InvalidResult)?;
            if end <= start {
                return Err(Error::InvalidResult);
            }
            result.push(WordTiming {
                text: text.to_owned(),
                start_flicks: start,
                end_flicks: end,
                speaker,
                confidence_permille: conf,
            });
        }
        boundary = t.text.ends_with(char::is_whitespace);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    #[test]
    fn uploads_only_the_excerpt_and_erases_remote_objects() {
        let path = std::env::temp_dir().join(format!("{}.wav", uuid::Uuid::now_v7()));
        let size = 64000_u32;
        let mut wav = vec![];
        wav.extend(b"RIFF");
        wav.extend((size + 36).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16_u32.to_le_bytes());
        wav.extend([1, 0, 1, 0]);
        wav.extend(16000_u32.to_le_bytes());
        wav.extend(32000_u32.to_le_bytes());
        wav.extend([2, 0, 16, 0]);
        wav.extend(b"data");
        wav.extend(size.to_le_bytes());
        wav.resize(44 + 32000, 0x33);
        wav.resize(44 + 64000, 0x44);
        std::fs::write(&path, wav).unwrap();
        let req = RegionalSpeechRequest::new(
            "".into(),
            "eu".into(),
            "synthetic".into(),
            TranscribeRequest {
                audio_path: path.to_string_lossy().into(),
                start_flicks: FPS,
                end_flicks: FPS * 2,
                locale: "en-US".into(),
            },
            vec!["Tauri".into()],
        );
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", server.local_addr().unwrap());
        let fixture = thread::spawn(move || {
            for (expected, response) in [
                ("POST /v1/files ", r#"{"id":"f1"}"#),
                ("POST /v1/transcriptions ", r#"{"id":"j1"}"#),
                ("GET /v1/transcriptions/j1 ", r#"{"status":"processing"}"#),
                ("GET /v1/transcriptions/j1 ", r#"{"status":"completed"}"#),
                (
                    "GET /v1/transcriptions/j1/transcript ",
                    r#"{"tokens":[{"text":"Tau","start_ms":0,"end_ms":200,"speaker":"1","confidence":0.9},{"text":"ri","start_ms":200,"end_ms":400,"speaker":"1","confidence":0.97},{"text":" works","start_ms":500,"end_ms":900,"speaker":"2"},{"text":"."}]}"#,
                ),
                ("DELETE /v1/transcriptions/j1 ", "{}"),
                ("DELETE /v1/files/f1 ", "{}"),
            ] {
                let (mut socket, _) = server.accept().unwrap();
                let mut reader = BufReader::new(&socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with(expected));
                let mut size = 0;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        size = n.trim().parse().unwrap();
                    }
                }
                let mut bytes = vec![0; size];
                reader.read_exact(&mut bytes).unwrap();
                if expected == "POST /v1/files " {
                    let pos = bytes.windows(4).position(|s| s == b"RIFF").unwrap();
                    assert_eq!(
                        u32::from_le_bytes(bytes[pos + 40..pos + 44].try_into().unwrap()),
                        32000
                    );
                    assert!(bytes[pos + 44..pos + 44 + 32000].iter().all(|n| *n == 0x44));
                }
                if expected == "POST /v1/transcriptions " {
                    let v: Value = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(v["context"]["terms"][0], "Tauri");
                    assert_eq!(v["language_hints"][0], "en");
                    assert_eq!(v["enable_speaker_diarization"], true);
                }
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response.len(),
                    response
                )
                .unwrap();
            }
        });
        let result = req
            .run_at(
                &Client::builder().no_proxy().build().unwrap(),
                &base,
                Duration::ZERO,
            )
            .unwrap();
        fixture.join().unwrap();
        assert_eq!(
            (
                result[0].text.as_str(),
                result[0].start_flicks,
                result[0].speaker,
                result[0].confidence_permille
            ),
            ("Tauri", FPS, Some(1), Some(900))
        );
        assert_eq!(
            (result[1].text.as_str(), result[1].speaker),
            ("works.", Some(2))
        );
        req.cancel();
        assert_eq!(req.run(), Err(Error::Cancelled));
        std::fs::remove_file(path).unwrap();
    }
}
