use super::*;
use crate::transcribe::{
    installation::OfflineModelInstallation, regional::RegionalSpeechRequest,
    whisper::OfflineSpeechRequest,
};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum ProjectSpeechRoute {
    Local,
    Waiting {
        region: String,
        model: String,
        connected: bool,
    },
    Regional {
        directory: String,
        region: String,
        model: String,
        terms: Vec<String>,
    },
}

impl ProjectSpeechRoute {
    fn unavailable() -> Self {
        Self::Waiting {
            region: String::new(),
            model: String::new(),
            connected: false,
        }
    }

    fn from_settings(
        root: &Value,
        directory: String,
        captions: &crate::captions::Captions,
    ) -> Self {
        let Some(settings) = root.get("transcription").and_then(Value::as_object) else {
            return Self::unavailable();
        };
        if settings.get("engine").and_then(Value::as_str) != Some("soniox")
            || captions.consent.contains("speech:local")
        {
            return Self::Local;
        }
        let config = &root["transcription"]["soniox"];
        let region = config["region"].as_str().unwrap_or_default().to_owned();
        let model = config["model"].as_str().unwrap_or_default().to_owned();
        if config["status"] != "connected" || model.is_empty() {
            return Self::Waiting {
                region,
                model,
                connected: false,
            };
        }
        let terms: BTreeSet<_> = captions
            .glossary
            .iter()
            .map(|term| term.text.as_str())
            .chain(
                root["glossary"]["app"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|term| term["text"].as_str()),
            )
            .map(str::to_owned)
            .collect();
        Self::Regional {
            directory,
            region,
            model,
            terms: terms.into_iter().collect(),
        }
    }
}

struct CancelOnDrop<F: Fn()>(F);
impl<F: Fn()> Drop for CancelOnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

// Blocking decoders must leave their caller free to drop the future and cancel the worker.
async fn decode(
    run: impl FnOnce() -> Result<Vec<WordTiming>, TranscribeError> + Send + 'static,
    cancel: impl Fn() + Send,
) -> Result<Vec<WordTiming>, TranscribeError> {
    let _guard = CancelOnDrop(cancel);
    let (send, receive) = futures_channel::oneshot::channel();
    std::thread::Builder::new()
        .name("ugli-project-speech".into())
        .spawn(move || {
            let _ = send.send(run());
        })
        .map_err(|_| TranscribeError::Other)?;
    receive.await.map_err(|_| TranscribeError::Other)?
}

pub(super) struct ProjectSpeech {
    route: RwLock<ProjectSpeechRoute>,
    installation: Arc<OfflineModelInstallation>,
    local_override: Option<Arc<dyn Transcriber>>,
}

#[async_trait::async_trait]
impl Transcriber for ProjectSpeech {
    fn engine_id(&self) -> String {
        match &*self.route.read().unwrap_or_else(|p| p.into_inner()) {
            ProjectSpeechRoute::Local => self.local_override.as_ref().map_or_else(
                || "whisper.cpp/large-v3-turbo".into(),
                |local| local.engine_id(),
            ),
            ProjectSpeechRoute::Waiting { .. } => "awaiting-speech-consent".into(),
            ProjectSpeechRoute::Regional { region, model, .. } => {
                format!("soniox/{region}/{model}")
            }
        }
    }

    async fn transcribe(
        &self,
        request: TranscribeRequest,
    ) -> Result<Vec<WordTiming>, TranscribeError> {
        let route = self.route.read().unwrap_or_else(|p| p.into_inner()).clone();
        match route {
            ProjectSpeechRoute::Local => {
                if let Some(local) = &self.local_override {
                    return local.transcribe(request).await;
                }
                let model = self.installation.active_model()?;
                let job = OfflineSpeechRequest::new();
                let worker = job.clone();
                decode(
                    move || worker.run(&model, request).map(|output| output.words),
                    move || job.cancel(),
                )
                .await
            }
            ProjectSpeechRoute::Waiting { .. } => Err(TranscribeError::Other),
            ProjectSpeechRoute::Regional {
                directory,
                region,
                model,
                terms,
            } => {
                let job = RegionalSpeechRequest::new(directory, region, model, request, terms);
                let worker = job.clone();
                decode(move || worker.run(), move || job.cancel()).await
            }
        }
    }
}

#[cfg_attr(feature = "ffi", uniffi::export)]
impl Engine {
    pub fn register_project_speech(
        &self,
        installation: Arc<OfflineModelInstallation>,
        local_override: Option<Arc<dyn Transcriber>>,
    ) -> Result<(), TranscribeError> {
        let router = Arc::new(ProjectSpeech {
            route: RwLock::new(ProjectSpeechRoute::unavailable()),
            installation,
            local_override,
        });
        self.transcription.register(router.clone())?;
        self.project_speech
            .set(router)
            .map_err(|_| TranscribeError::AlreadyRegistered)
    }

    pub fn refresh_project_speech(&self, directory: String) -> ProjectSpeechRoute {
        let Some(router) = self.project_speech.get() else {
            return ProjectSpeechRoute::unavailable();
        };
        let route = crate::settings::read_setup_settings(directory.clone(), "en".into())
            .ok()
            .and_then(|settings| serde_json::from_str::<Value>(&settings.settings_json).ok())
            .and_then(|root| {
                // The local default needs no project data or glossary.
                if root["transcription"].is_object() && root["transcription"]["engine"] != "soniox"
                {
                    Some(ProjectSpeechRoute::Local)
                } else {
                    self.document().ok().map(|(doc, _)| {
                        ProjectSpeechRoute::from_settings(&root, directory, &doc.captions)
                    })
                }
            })
            .unwrap_or_else(ProjectSpeechRoute::unavailable);
        *router.route.write().unwrap_or_else(|p| p.into_inner()) = route.clone();
        route
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_honors_connection_and_project_local_override_without_network() {
        let mut settings = serde_json::json!({
            "transcription":{"engine":"soniox","soniox":{"model":"stt","region":"eu","status":"none"}},
            "glossary":{"app":[{"text":"Ugli"},{"text":"Ugli"}]}
        });
        let mut captions = crate::captions::Captions::default();
        let route = |root: &Value, captions: &crate::captions::Captions| {
            ProjectSpeechRoute::from_settings(root, "settings".into(), captions)
        };
        assert!(matches!(
            route(&settings, &captions),
            ProjectSpeechRoute::Waiting { .. }
        ));
        settings["transcription"]["soniox"]["status"] = "connected".into();
        assert_eq!(
            route(&settings, &captions),
            ProjectSpeechRoute::Regional {
                directory: "settings".into(),
                region: "eu".into(),
                model: "stt".into(),
                terms: vec!["Ugli".into()]
            }
        );
        captions.consent.insert("speech:local".into());
        assert_eq!(route(&settings, &captions), ProjectSpeechRoute::Local);
    }
}
