use std::collections::BTreeMap;

use crate::gateway::upstreamclient::UpstreamError;
use crate::protocol::pyjson::{PyDict, PyNum, PyVal, py_str, py_truthy};
use crate::server::handler::HandlerGateway;
use crate::server::{ChatGateway, StreamEvent, StreamGateway, StreamSignal};

use super::client::{FireflyClient, Model};
use super::config::Config;

/// Per-request options that the OpenAI body carries but the copied gateway
/// trait does not. The HTTP shell sets them on the concrete gateway before
/// dispatching the request.
pub trait TurnOptions {
    fn set_turn_options(&mut self, body: &PyDict);
    /// Replace an omitted / alias model with the concrete first model slug so
    /// the response echoes a model that actually appears in `/v1/models`.
    fn fill_default_model(&mut self, _body: &mut PyDict) {}
}

#[derive(Default)]
struct Turn {
    thinking: bool,
    mode: String,
    skills: Vec<String>,
}

pub struct FireflyGateway {
    pub cfg: Config,
    client: FireflyClient,
    api_key: String,
    env: BTreeMap<String, String>,
    turn: Turn,
}

impl FireflyGateway {
    pub fn new(cfg: Config, env: BTreeMap<String, String>) -> Result<Self, UpstreamError> {
        let client = FireflyClient::new(cfg.clone())?;
        let api_key = cfg.api_key.clone().unwrap_or_default();
        Ok(Self {
            cfg,
            client,
            api_key,
            env,
            turn: Turn {
                mode: "chat".into(),
                ..Turn::default()
            },
        })
    }

    pub fn warmup(&self) {
        self.client.warmup();
    }

    pub fn is_ready(&self) -> bool {
        true
    }

    pub fn models(&self) -> Result<Vec<Model>, UpstreamError> {
        self.client.models(false)
    }

    pub fn auth_configured(&self) -> bool {
        self.client.auth_configured()
    }

    fn upstream_models_py(&self) -> Result<Vec<PyVal>, UpstreamError> {
        let list = self.client.models(false)?;
        Ok(list
            .into_iter()
            .map(|m| {
                let mut d = PyDict::new();
                d.set("modelCode", PyVal::Str(m.slug()));
                d.set("modelName", PyVal::Str(m.name));
                d.set("kind", PyVal::Str("upstream".into()));
                d.set(
                    "reasoningEffort",
                    PyVal::Str("minimal,low,medium,high".into()),
                );
                PyVal::Dict(d)
            })
            .collect())
    }
}

impl TurnOptions for FireflyGateway {
    fn fill_default_model(&mut self, body: &mut PyDict) {
        let needs_default = match body.get("model") {
            None => true,
            Some(v) => {
                let m = py_str(v);
                let m = m.trim();
                m.is_empty() || m == "auto" || m == crate::openai::DEFAULT_MODEL_ID
            }
        };
        if needs_default && let Ok(model) = self.client.resolve_model(None) {
            body.set("model", PyVal::Str(model.slug()));
        }
    }

    fn set_turn_options(&mut self, body: &PyDict) {
        let thinking = match body.get("thinking") {
            Some(v) => py_truthy(v),
            None => match body.get("reasoning_effort").map(py_str) {
                Some(v) => {
                    let v = v.trim().to_ascii_lowercase();
                    !(v.is_empty() || v == "none" || v == "minimal")
                }
                None => false,
            },
        };
        let mode = body
            .get("mode")
            .map(py_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "chat".into());
        let mut skills = Vec::new();
        for key in ["skill_ids", "skillIds"] {
            if let Some(PyVal::List(items)) = body.get(key) {
                for item in items {
                    if let PyVal::Str(s) = item
                        && !s.is_empty()
                    {
                        skills.push(s.clone());
                    }
                }
            }
        }
        self.turn = Turn {
            thinking,
            mode,
            skills,
        };
    }
}

impl HandlerGateway for FireflyGateway {
    fn api_key(&self) -> String {
        self.api_key.clone()
    }

    fn include_default_model(&self) -> bool {
        false
    }

    fn upstream_models(&mut self, _course: &str) -> Result<Vec<PyVal>, String> {
        self.upstream_models_py()
            .map_err(|e| e.message().to_owned())
    }

    fn courses(&self) -> Option<Vec<PyVal>> {
        None
    }

    fn agent_of_course(&self, _cid: &str) -> Result<PyVal, String> {
        Ok(PyVal::None)
    }

    fn map_info(&self, _cid: &str) -> Result<PyVal, String> {
        Err("map info is not available for this upstream".into())
    }
}

impl ChatGateway for FireflyGateway {
    fn api_key(&self) -> String {
        self.api_key.clone()
    }

    fn split_model(&mut self, model: &str) -> Result<(String, String), UpstreamError> {
        let requested = if model.trim().is_empty()
            || model == "auto"
            || model == crate::openai::DEFAULT_MODEL_ID
        {
            None
        } else {
            Some(model)
        };
        let m = self.client.resolve_model(requested)?;
        Ok((String::new(), m.id))
    }

    fn is_auto(&self, _model: &str) -> bool {
        false
    }

    fn course_model_codes(&self, _course: &str) -> Vec<String> {
        Vec::new()
    }

    fn split_course_only(&self, _model: &str) -> String {
        String::new()
    }

    fn courses(&self) -> Vec<PyVal> {
        Vec::new()
    }

    fn resolve_auto(
        &self,
        _model: &str,
        _agent_mode: bool,
        _prompt_chars: usize,
        _force_lane: bool,
    ) -> Result<(String, String), UpstreamError> {
        Err(UpstreamError::Named(
            "Error".into(),
            "resolve_auto is not available for this upstream".into(),
        ))
    }

    fn resolve(&mut self, _course: &str) -> Result<PyVal, UpstreamError> {
        // This upstream has no course dimension; `prepare_chat` only uses the
        // result as a readiness check, so an empty target is the right answer.
        Ok(PyVal::Dict(PyDict::new()))
    }

    fn ask(
        &mut self,
        _course: &str,
        question: &str,
        model: &str,
    ) -> Result<(String, String), UpstreamError> {
        self.client.chat(
            question,
            model,
            self.turn.thinking,
            &self.turn.mode,
            &self.turn.skills,
        )
    }

    fn set_clean_time(&mut self, _ct: &str) {}

    fn trace(&self, _kind: &str, _text: &str, _extra: Option<&PyDict>) {
        // The upstream trace is intentionally not persisted here: keeping the
        // request bodies out of logs is the safer default for this gateway.
        let _ = &self.env;
    }
}

impl StreamGateway for FireflyGateway {
    fn ask_stream_cb(
        &mut self,
        _course: &str,
        question: &str,
        model: &str,
        _read_timeout: i64,
        on: &mut dyn FnMut(StreamSignal) -> Result<bool, UpstreamError>,
    ) -> Result<(), UpstreamError> {
        let mut result: Result<(), UpstreamError> = Ok(());
        let mut forward = |kind: &str, text: &str| -> bool {
            match on(StreamSignal::Event((
                kind.to_string(),
                PyVal::Str(text.to_string()),
            ))) {
                Ok(keep) => keep,
                Err(e) => {
                    result = Err(e);
                    false
                }
            }
        };
        self.client.chat_stream(
            question,
            model,
            self.turn.thinking,
            &self.turn.mode,
            &self.turn.skills,
            &mut forward,
        )?;
        result
    }

    fn ask_stream(
        &mut self,
        course: &str,
        question: &str,
        model: &str,
    ) -> Result<Vec<StreamEvent>, UpstreamError> {
        let mut events = Vec::new();
        self.ask_stream_cb(course, question, model, 0, &mut |sig| {
            if let StreamSignal::Event(e) = sig {
                events.push(e);
            }
            Ok(true)
        })?;
        Ok(events)
    }
}

/// Small helper used by the HTTP shell for `/health`-style reporting.
pub fn model_count(gw: &FireflyGateway) -> Option<PyVal> {
    gw.models()
        .ok()
        .map(|m| PyVal::Num(PyNum::new(m.len().to_string())))
}
