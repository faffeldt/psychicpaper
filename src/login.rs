//! Signs in to ChatGPT, so that the AI runs on the reader's plan instead of an API key.
//!
//! OpenAI only sends the browser back to 127.0.0.1, see <https://developers.openai.com/siwc/token-sharing-open-source>.
//! That reaches this service when both run on the same computer.
//! Otherwise the browser cannot open the page, and the reader pastes its address instead.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jiff::Timestamp;
use reqwest::{Client, header::CONTENT_TYPE};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::{Url, form_urlencoded};
use uuid::Uuid;

use crate::db::{self, Db, Session};

pub const CALLBACK_PATH: &str = "/auth/callback";
const OPENAI: &str = "https://auth.openai.com/api/accounts";
/// The first sign-in uses this and gets an ID of its own.
const NEW_CLIENT: &str = "dynamic_agent_client";
const RESOURCE: &str = "https://api.openai.com/v1";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
/// Renewing early keeps a token from running out in the middle of a request.
const MARGIN: i64 = 5 * 60;
/// Answers after which only a new sign-in helps.
const ENDED: [&str; 6] = [
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "refresh_token_reused",
];

#[derive(Clone)]
pub struct Login(Arc<Inner>);

struct Inner {
    db: Db,
    client: Client,
    openai: String,
    callback: String,
    /// The sign-in that is waiting for the reader.
    attempt: Mutex<Option<Attempt>>,
    /// Each refresh token works only once, so there must never be two requests with the same one.
    turn: tokio::sync::Mutex<()>,
}

#[derive(Clone)]
struct Attempt {
    state: String,
    verifier: String,
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
    scope: String,
}

/// OpenAI's code for why there are no tokens.
struct Refusal(String);

impl Login {
    pub fn new(db: Db, port: u16) -> Result<Self> {
        Self::with_provider(db, port, OPENAI.into())
    }

    fn with_provider(db: Db, port: u16, openai: String) -> Result<Self> {
        Ok(Self(Arc::new(Inner {
            db,
            client: Client::builder()
                .user_agent(concat!("psychicpaper/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(30))
                .build()
                .context("cannot create the HTTP client")?,
            openai,
            callback: format!("http://127.0.0.1:{port}{CALLBACK_PATH}"),
            attempt: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
        })))
    }

    pub async fn is_signed_in(&self) -> Result<bool> {
        Ok(self.0.db.call(db::login).await?.session.is_some())
    }

    /// Where the reader's browser ends up after the sign-in.
    pub fn callback(&self) -> &str {
        &self.0.callback
    }

    /// The page at OpenAI where the reader signs in. Stays valid until it was used.
    pub async fn address(&self) -> Result<String> {
        let login = self.0.db.call(db::login).await?;
        let attempt = self
            .attempt()
            .get_or_insert_with(|| Attempt {
                state: secret(),
                verifier: secret(),
            })
            .clone();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&attempt.verifier));
        let scope = format!("openid profile email offline_access resource.invoke {PLAN_SCOPE}");
        // We never use the ID token, so nothing checks the nonce. OpenAI still asks for one.
        let nonce = secret();
        let mut fields = vec![
            ("client_id", login.client_id.as_deref().unwrap_or(NEW_CLIENT)),
            ("ext_agent_host_id", &login.host_id),
            ("response_type", "code"),
            ("redirect_uri", &self.0.callback),
            ("resource", RESOURCE),
            ("scope", &scope),
            ("state", &attempt.state),
            ("nonce", &nonce),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ];
        if login.client_id.is_none() {
            fields.push(("agent_name_hint", "psychicpaper"));
        }
        Ok(format!("{}/authorize?{}", self.0.openai, encode(&fields)))
    }

    /// Takes the address the browser ended up at. Errors are written for the reader.
    pub async fn finish(&self, address: &str) -> Result<()> {
        let url = Url::parse(address.trim()).context("That is not a full address")?;
        let answer: HashMap<_, _> = url.query_pairs().into_owned().collect();
        let attempt = self
            .attempt()
            .take_if(|attempt| answer.get("state") == Some(&attempt.state))
            .context("That address does not belong to this sign-in")?;
        if let Some(error) = answer.get("error") {
            bail!("OpenAI did not finish the sign-in: {error}");
        }
        let code = answer.get("code").context("The address contains no code from OpenAI")?;

        let _turn = self.0.turn.lock().await;
        let saved = self.0.db.call(db::login).await?.client_id;
        let client_id = answer
            .get("client_id")
            .cloned()
            .or(saved)
            .context("The address contains no client ID from OpenAI")?;
        let fields = [
            ("grant_type", "authorization_code"),
            ("client_id", &client_id),
            ("code", code),
            ("code_verifier", &attempt.verifier),
            ("redirect_uri", &self.0.callback),
            ("resource", RESOURCE),
        ];
        let tokens = self
            .request(&fields)
            .await?
            .map_err(|Refusal(code)| anyhow!("OpenAI did not accept the sign-in: {code}"))?;
        ensure!(
            tokens.scope.split_whitespace().any(|scope| scope == PLAN_SCOPE),
            "OpenAI did not allow the use of your ChatGPT plan"
        );
        self.save(Some(client_id), tokens).await?;
        tracing::info!("signed in to ChatGPT");
        Ok(())
    }

    pub async fn sign_out(&self) -> Result<()> {
        let _turn = self.0.turn.lock().await;
        let login = self.0.db.call(db::login).await?;
        let (Some(client_id), Some(session)) = (login.client_id, login.session) else {
            return Ok(());
        };
        self.0.db.call(db::end_login).await?;
        let fields = [
            ("token", session.refresh.as_str()),
            ("token_type_hint", "refresh_token"),
            ("client_id", &client_id),
        ];
        let revoked = self.post("revoke", &fields).await;
        if let Err(error) = revoked.and_then(|response| Ok(response.error_for_status()?)) {
            tracing::warn!("the login is deleted here, but OpenAI did not confirm it: {error:#}");
        }
        Ok(())
    }

    /// A token for the AI requests, renewed when needed.
    pub async fn token(&self) -> Result<String> {
        let login = self.clone();
        // In a task of its own: a cancelled ranking would otherwise lose the new refresh token, and with it the login.
        tokio::spawn(async move { login.fresh_token().await }).await?
    }

    async fn fresh_token(&self) -> Result<String> {
        let _turn = self.0.turn.lock().await;
        let login = self.0.db.call(db::login).await?;
        let (Some(client_id), Some(session)) = (login.client_id, login.session) else {
            bail!("nobody is signed in to ChatGPT");
        };
        if session.expires_at > Timestamp::now().as_second() + MARGIN {
            return Ok(session.access);
        }
        let fields = [
            ("grant_type", "refresh_token"),
            ("client_id", &client_id),
            ("refresh_token", &session.refresh),
            ("resource", RESOURCE),
        ];
        match self.request(&fields).await? {
            Ok(tokens) => self.save(None, tokens).await,
            Err(Refusal(code)) if ENDED.contains(&code.as_str()) => {
                self.0.db.call(db::end_login).await?;
                bail!("the ChatGPT login has ended")
            }
            Err(Refusal(code)) => bail!("OpenAI did not renew the ChatGPT login: {code}"),
        }
    }

    /// Makes the next request renew the token, which also finds out whether the login still exists.
    pub async fn distrust_token(&self) -> Result<()> {
        self.0.db.call(db::expire_login).await
    }

    async fn save(&self, client_id: Option<String>, tokens: Tokens) -> Result<String> {
        let access = tokens.access_token.clone();
        let session = Session {
            access: tokens.access_token,
            refresh: tokens.refresh_token,
            expires_at: Timestamp::now().as_second() + tokens.expires_in,
        };
        self.0
            .db
            .call(move |tx| db::save_login(tx, client_id.as_deref(), &session))
            .await?;
        Ok(access)
    }

    async fn request(&self, fields: &[(&str, &str)]) -> Result<Result<Tokens, Refusal>> {
        #[derive(Deserialize)]
        struct Failure {
            error: String,
        }
        let response = self.post("token", fields).await?;
        let status = response.status();
        let body = response.text().await.map_err(reqwest::Error::without_url)?;
        if status.is_success() {
            // The error could quote the body, which contains the tokens.
            let tokens = serde_json::from_str(&body).map_err(|_| anyhow!("OpenAI sent an unexpected answer"))?;
            return Ok(Ok(tokens));
        }
        match serde_json::from_str::<Failure>(&body) {
            Ok(failure) if status.is_client_error() => Ok(Err(Refusal(failure.error))),
            _ => bail!("OpenAI answered the sign-in with HTTP {status}"),
        }
    }

    async fn post(&self, path: &str, fields: &[(&str, &str)]) -> Result<reqwest::Response> {
        self.0
            .client
            .post(format!("{}/oauth/{path}", self.0.openai))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(encode(fields))
            .send()
            .await
            .map_err(|error| anyhow::Error::from(error.without_url()).context("Cannot reach OpenAI"))
    }

    fn attempt(&self) -> std::sync::MutexGuard<'_, Option<Attempt>> {
        self.0.attempt.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn encode(fields: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
}

/// 244 random bits.
fn secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

#[cfg(test)]
pub mod fake {
    use std::path::Path;

    use axum::{Json, Router, extract::Path as UrlPath, http::StatusCode, routing::post};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    use super::*;

    pub type Requests = Arc<Mutex<Vec<HashMap<String, String>>>>;

    /// Hands out numbered tokens, and refuses every refresh token but the latest.
    pub async fn login(expires_in: i64) -> (Login, Requests) {
        let requests = Requests::default();
        let log = requests.clone();
        let handler = move |UrlPath(path): UrlPath<String>, body: String| async move {
            let mut fields: HashMap<String, String> = form_urlencoded::parse(body.as_bytes()).into_owned().collect();
            let mut log = log.lock().unwrap();
            let is_stale = fields
                .get("refresh_token")
                .is_some_and(|token| *token != format!("refresh-{}", log.len()));
            fields.insert("path".into(), path);
            log.push(fields);
            if is_stale {
                return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})));
            }
            let number = log.len();
            let tokens: Value = json!({
                "access_token": format!("access-{number}"),
                "refresh_token": format!("refresh-{number}"),
                "expires_in": expires_in,
                "scope": format!("openid {PLAN_SCOPE}"),
            });
            (StatusCode::OK, Json(tokens))
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new().route("/oauth/{path}", post(handler));
        tokio::spawn(async move { axum::serve(listener, router).await });
        let db = Db::open(Path::new(":memory:")).unwrap();
        (Login::with_provider(db, 8080, url).unwrap(), requests)
    }

    /// The address OpenAI would send the browser to.
    pub async fn answer(login: &Login) -> String {
        let url = Url::parse(&login.address().await.unwrap()).unwrap();
        let (_, state) = url.query_pairs().find(|(name, _)| name == "state").unwrap();
        format!("{}?code=c0de&client_id=mine&state={state}", login.callback())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 60 * 60;

    #[tokio::test]
    async fn signing_in_uses_the_code_once_and_keeps_the_issued_client() {
        let (login, requests) = fake::login(HOUR).await;
        assert!(login.token().await.is_err());
        let first = login.address().await.unwrap();
        assert!(first.contains("client_id=dynamic_agent_client") && first.contains("agent_name_hint=psychicpaper"));
        assert!(first.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8080%2Fauth%2Fcallback"));

        let answer = fake::answer(&login).await;
        assert!(login.finish(&answer.replace("state=", "state=x")).await.is_err());
        login.finish(&answer).await.unwrap();
        assert!(login.finish(&answer).await.is_err());

        assert_eq!(login.token().await.unwrap(), "access-1");
        let sent = requests.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0]["code"].as_str(), sent[0]["client_id"].as_str()),
            ("c0de", "mine")
        );
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&sent[0]["code_verifier"]));
        assert!(first.contains(&challenge));

        login.sign_out().await.unwrap();
        assert!(!login.is_signed_in().await.unwrap());
        assert_eq!(requests.lock().unwrap()[1]["token"], "refresh-1");
        let again = login.address().await.unwrap();
        assert!(again.contains("client_id=mine") && !again.contains("agent_name_hint"));
    }

    #[tokio::test]
    async fn an_old_token_is_renewed_once_for_everyone() {
        let (login, requests) = fake::login(HOUR).await;
        login.finish(&fake::answer(&login).await).await.unwrap();
        login.distrust_token().await.unwrap();

        let (one, two) = tokio::join!(login.token(), login.token());

        assert_eq!((one.unwrap().as_str(), two.unwrap().as_str()), ("access-2", "access-2"));
        assert_eq!(requests.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_cancelled_request_does_not_lose_the_renewed_login() {
        let (login, requests) = fake::login(HOUR).await;
        login.finish(&fake::answer(&login).await).await.unwrap();
        login.distrust_token().await.unwrap();

        let is_sent = async {
            while requests.lock().unwrap().len() < 2 {
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            _ = login.token() => panic!("the answer came too early"),
            () = is_sent => {}
        }

        assert_eq!(login.token().await.unwrap(), "access-2");
    }

    #[tokio::test]
    async fn a_login_that_openai_ended_needs_a_new_sign_in() {
        let (login, requests) = fake::login(HOUR).await;
        login.finish(&fake::answer(&login).await).await.unwrap();
        // Another request takes the number, which makes our refresh token an old one.
        requests.lock().unwrap().push(HashMap::new());
        login.distrust_token().await.unwrap();

        assert!(login.token().await.is_err());
        assert!(!login.is_signed_in().await.unwrap());
    }
}
