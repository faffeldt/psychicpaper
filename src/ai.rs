//! A small client for providers that speak the OpenAI Responses API.

use std::{process::Stdio, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{
    Client, StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};

use crate::{
    config::{AiConfig, Key},
    login::Login,
};

const ANSWER_LIMIT: Duration = Duration::from_secs(180);
/// The provider's code for a request whose content it does not accept.
const REFUSED: &str = "invalid_prompt";
const KEY_COMMAND_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Ai {
    client: Client,
    url: String,
    key: Key,
    login: Login,
}

#[derive(Debug, Default, PartialEq)]
pub struct Answer {
    pub text: String,
    pub calls: Vec<Call>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Call {
    pub name: String,
    /// JSON, written by the model.
    pub arguments: String,
}

impl Ai {
    pub fn new(config: &AiConfig, login: Login) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .user_agent(concat!("psychicpaper/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(10))
                .timeout(ANSWER_LIMIT)
                .build()
                .context("cannot create the HTTP client")?,
            url: format!("{}/responses", config.url.trim_end_matches('/')),
            key: config.key.clone(),
            login,
        })
    }

    /// Fails when the provider cannot be used right now.
    /// `None` means it works, but did not give a complete answer to this request.
    pub async fn ask(
        &self,
        model: &str,
        instructions: &str,
        input: Vec<Value>,
        extra: Value,
    ) -> Result<Option<Answer>> {
        let mut body = json!({
            "model": model,
            "instructions": instructions,
            "input": input,
            "store": false,
            // A ChatGPT subscription refuses requests without it.
            "stream": true,
        });
        if let (Some(body), Value::Object(extra)) = (body.as_object_mut(), extra) {
            body.extend(extra);
        }
        let mut request = self
            .client
            .post(&self.url)
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string());
        if let Some(key) = self.key().await? {
            let mut header = HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| anyhow!("the key for the AI provider contains invalid characters"))?;
            header.set_sensitive(true);
            request = request.header(AUTHORIZATION, header);
        }

        let response = request.send().await.map_err(explain)?;
        let status = response.status();
        let body = response.text().await.map_err(explain)?;
        if status == StatusCode::UNAUTHORIZED && matches!(self.key, Key::ChatGpt) {
            self.login.distrust_token().await?;
        }
        if !status.is_success() {
            let details: String = body.chars().take(500).collect();
            if details.contains(REFUSED) {
                tracing::warn!("the AI provider refused a request: {details}");
                return Ok(None);
            }
            return Err(anyhow!(details).context(format!("the AI provider answered HTTP {status}")));
        }
        read_events(&body)
    }

    async fn key(&self) -> Result<Option<String>> {
        let command = match &self.key {
            Key::None => return Ok(None),
            Key::ChatGpt => return self.login.token().await.map(Some),
            Key::Value(key) => return Ok(Some(key.clone())),
            Key::Command(command) => command,
        };
        let output = Command::new("sh")
            .args(["-c", command])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = timeout(KEY_COMMAND_LIMIT, output)
            .await
            .context("the command for the AI key took too long")?
            .context("cannot run the command for the AI key")?;
        if !output.status.success() {
            let details = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(anyhow!(details).context("the command for the AI key failed"));
        }
        let key =
            String::from_utf8(output.stdout).map_err(|_| anyhow!("the command for the AI key printed no text"))?;
        ensure!(!key.trim().is_empty(), "the command for the AI key printed nothing");
        Ok(Some(key.trim().into()))
    }
}

fn explain(error: reqwest::Error) -> anyhow::Error {
    let message = if error.is_timeout() {
        "the AI provider took too long to answer"
    } else {
        "cannot reach the AI provider"
    };
    anyhow::Error::from(error.without_url()).context(message)
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Event {
    #[serde(rename = "response.completed")]
    Completed { response: Response },
    #[serde(rename = "response.incomplete")]
    Incomplete,
    #[serde(rename = "response.failed")]
    Failed { response: FailedResponse },
    #[serde(rename = "error")]
    Error {
        #[serde(default)]
        message: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Response {
    output: Vec<Output>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Output {
    Message {
        content: Vec<Content>,
    },
    FunctionCall(Call),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Content {
    OutputText {
        text: String,
    },
    Refusal,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct FailedResponse {
    error: Option<ResponseError>,
}

#[derive(Deserialize)]
struct ResponseError {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

fn read_events(body: &str) -> Result<Option<Answer>> {
    for data in body.lines().filter_map(|line| line.strip_prefix("data:")) {
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        match serde_json::from_str(data).context("the AI provider sent something unexpected")? {
            Event::Completed { response } => return Ok(answer(response)),
            Event::Incomplete => return Ok(None),
            Event::Failed { response } => {
                let error = response.error.context("the AI provider failed without a reason")?;
                // Everything else is about the provider, and would hit the next request as well.
                if error.code == REFUSED {
                    tracing::warn!("the AI provider refused a request: {}", error.message);
                    return Ok(None);
                }
                return Err(anyhow!("{}: {}", error.code, error.message).context("the AI provider failed"));
            }
            Event::Error { message } => return Err(anyhow!(message).context("the AI provider failed")),
            Event::Other => {}
        }
    }
    bail!("the AI provider stopped in the middle of its answer")
}

fn answer(response: Response) -> Option<Answer> {
    let mut answer = Answer::default();
    for output in response.output {
        match output {
            Output::Message { content } => {
                for part in content {
                    match part {
                        Content::OutputText { text } => answer.text.push_str(&text),
                        Content::Refusal => return None,
                        Content::Other => {}
                    }
                }
            }
            Output::FunctionCall(call) => answer.calls.push(call),
            Output::Other => {}
        }
    }
    Some(answer)
}

/// A provider for tests, which answers with the given outputs one after the other and records the requests.
#[cfg(test)]
pub mod fake {
    use std::{
        path::Path,
        sync::{Arc, Mutex},
    };

    use axum::{Router, http::HeaderMap, routing::post};
    use tokio::net::TcpListener;

    use super::*;
    use crate::db::Db;

    #[derive(Clone, Default)]
    pub struct Requests(Arc<Mutex<Vec<(String, Value)>>>);

    impl Requests {
        /// The authorization header and body of each request so far.
        pub fn all(&self) -> Vec<(String, Value)> {
            self.0.lock().unwrap().clone()
        }
    }

    pub fn text(text: impl ToString) -> Value {
        json!({"type": "message", "content": [{"type": "output_text", "text": text.to_string()}]})
    }

    pub fn call(name: &str, arguments: Value) -> Value {
        json!({"type": "function_call", "call_id": "1", "name": name, "arguments": arguments.to_string()})
    }

    pub fn completed(output: &[Value]) -> String {
        let event = json!({"type": "response.completed", "response": {"output": output}});
        format!("event: response.created\ndata: {{\"type\":\"response.created\"}}\n\ndata: {event}\n\n")
    }

    /// `respond` gets the number of the request, starting at 0, and its body.
    pub async fn provider(
        key: Key,
        respond: impl Fn(usize, &Value) -> String + Clone + Send + Sync + 'static,
    ) -> (Ai, Requests) {
        let requests = Requests::default();
        let log = requests.clone();
        let handler = move |headers: HeaderMap, body: String| async move {
            let body: Value = serde_json::from_str(&body).unwrap();
            let key = headers
                .get(AUTHORIZATION)
                .map_or("", |value| value.to_str().unwrap())
                .to_string();
            let number = {
                let mut log = log.0.lock().unwrap();
                log.push((key, body.clone()));
                log.len() - 1
            };
            respond(number, &body)
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, Router::new().route("/v1/responses", post(handler))).await });
        let config = AiConfig {
            url,
            key,
            ranking_model: None,
            chat_model: None,
        };
        let login = Login::new(Db::open(Path::new(":memory:")).unwrap(), 8080).unwrap();
        (Ai::new(&config, login).unwrap(), requests)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ask(ai: &Ai) -> Result<Option<Answer>> {
        ai.ask("some-model", "Be nice.", vec![], json!({"tools": []})).await
    }

    #[tokio::test]
    async fn the_key_comes_from_the_setting_or_a_command() {
        for (key, expected) in [
            (Key::None, ""),
            (Key::Value("secret".into()), "Bearer secret"),
            (Key::Command("echo fresh".into()), "Bearer fresh"),
        ] {
            let (ai, requests) = fake::provider(key, |_, _| fake::completed(&[fake::text("Hi")])).await;
            assert_eq!(ask(&ai).await.unwrap().unwrap().text, "Hi");
            assert_eq!(requests.all()[0].0, expected);
        }
        for command in ["true", "echo hidden; exit 1"] {
            let (ai, requests) = fake::provider(Key::Command(command.into()), |_, _| String::new()).await;
            let error = format!("{:#}", ask(&ai).await.unwrap_err());
            assert!(
                error.contains("command for the AI key") && !error.contains("hidden"),
                "{error}"
            );
            assert!(requests.all().is_empty());
        }
    }

    #[test]
    fn a_broken_provider_differs_from_an_unusable_answer() {
        let failed = |code| {
            let error = json!({"code": code, "message": "why"});
            format!(
                "data: {}\n\n",
                json!({"type": "response.failed", "response": {"error": error}})
            )
        };
        assert!(read_events(&failed("rate_limit_exceeded")).is_err());
        assert!(read_events("data: {\"type\":\"response.created\"}\n\n").is_err());
        assert!(read_events("data: {\"type\":\"error\",\"message\":\"why\"}\n\n").is_err());

        assert_eq!(read_events(&failed("invalid_prompt")).unwrap(), None);
        assert_eq!(
            read_events("data: {\"type\":\"response.incomplete\"}\n\n").unwrap(),
            None
        );
        let refusal = json!({"type": "message", "content": [{"type": "refusal", "refusal": "No."}]});
        assert_eq!(read_events(&fake::completed(&[refusal])).unwrap(), None);
    }

    #[test]
    fn text_and_calls_are_read_from_the_finished_answer() {
        let events = fake::completed(&[
            json!({"type": "reasoning", "summary": []}),
            fake::text("One "),
            fake::text("two"),
            fake::call("remove_source", json!({"id": 4})),
        ]);
        let answer = read_events(&events).unwrap().unwrap();
        assert_eq!(answer.text, "One two");
        assert_eq!(answer.calls.len(), 1);
        assert_eq!(answer.calls[0].name, "remove_source");
        assert_eq!(answer.calls[0].arguments, r#"{"id":4}"#);
    }
}
