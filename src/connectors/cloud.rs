//! Optional public desktop clients. The consent page is copied to the same computer's
//! browser; the authorization code is accepted only by the short-lived loopback receiver.
use super::{Action, Problem, Provider, Result, State, Updates, challenge, required};
use crate::bridge::SharedSecrets;
use byok_device::identity::Secrets;
use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, ClientId, CsrfToken, PkceCodeChallenge, RedirectUrl,
    Scope, TokenResponse, TokenUrl,
    basic::{BasicClient, BasicTokenResponse},
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};
use zeroize::Zeroizing;

#[derive(Serialize, Deserialize)]
struct Account {
    client: String,
    subject: String,
    email: String,
    token: BasicTokenResponse,
    expires: u64,
}
fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Problem::Invalid)
}
impl Account {
    fn view(&self) -> State {
        State::Connected {
            account: self.email.clone(),
            profile: self.subject.clone(),
        }
    }
    fn write(&self, keys: &SharedSecrets, slot: &str) -> Result<()> {
        let bytes = Zeroizing::new(serde_json::to_vec(self).map_err(|_| Problem::Storage)?);
        keys.write(slot, &bytes).map_err(|_| Problem::Storage)
    }
}
fn scopes(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Google => &[
            "openid",
            "email",
            "https://www.googleapis.com/auth/drive.file",
        ],
        Provider::OneDrive => &[
            "openid",
            "email",
            "offline_access",
            "User.Read",
            "Files.ReadWrite.AppFolder",
        ],
        Provider::Outlook => &[
            "openid",
            "email",
            "offline_access",
            "User.Read",
            "Mail.ReadWrite",
            "Calendars.Read",
        ],
        _ => unreachable!(),
    }
}
async fn callback(listener: TcpListener, csrf: &CsrfToken) -> Result<AuthorizationCode> {
    let port = listener.local_addr().map_err(|_| Problem::Auth)?.port();
    loop {
        let (stream, _) = listener.accept().await.map_err(|_| Problem::Auth)?;
        let mut reader = BufReader::new(stream.take(8192));
        let mut line = String::new();
        if !matches!(
            timeout(Duration::from_secs(3), reader.read_line(&mut line)).await,
            Ok(Ok(1..))
        ) {
            continue;
        }
        let mut request = line.split_whitespace();
        let Some(path) = request
            .next()
            .filter(|p| *p == "GET")
            .and_then(|_| request.next())
            .filter(|s| s.starts_with("/callback?"))
        else {
            continue;
        };
        let Ok(url) = url::Url::parse(&format!("http://127.0.0.1:{port}{path}")) else {
            continue;
        };
        let mut state = None;
        let mut code = None;
        let mut error = false;
        for (k, v) in url.query_pairs() {
            match &*k {
                "state" if state.is_none() => state = Some(v.into_owned()),
                "code" if code.is_none() => code = Some(v.into_owned()),
                "error" | "code" | "state" => error = true,
                _ => {}
            }
        }
        if state.as_deref() != Some(csrf.secret()) {
            continue;
        }
        let mut socket = reader.into_inner().into_inner();
        let _=socket.write_all(b"HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nReturn to Boki to check authorization.").await;
        if error {
            return Err(Problem::Auth);
        }
        return code
            .filter(|s| !s.is_empty())
            .map(AuthorizationCode::new)
            .ok_or(Problem::Auth);
    }
}
pub(super) async fn run(
    p: Provider,
    action: Action,
    expected: &State,
    keys: &SharedSecrets,
    updates: &Updates,
) -> Result<State> {
    let id = p.client_id().ok_or(Problem::Missing)?;
    let slot = format!("boki.oauth.{p:?}.v1");
    if matches!(action, Action::Logout) {
        keys.delete(&slot).map_err(|_| Problem::Storage)?;
        return Ok(State::Off);
    }
    let google = p == Provider::Google;
    let (auth, token, identity) = if google {
        (
            "https://accounts.google.com/o/oauth2/v2/auth",
            "https://oauth2.googleapis.com/token",
            "https://openidconnect.googleapis.com/v1/userinfo",
        )
    } else {
        (
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://login.microsoftonline.com/common/oauth2/v2.0/token",
            "https://graph.microsoft.com/v1.0/me?$select=id,mail,userPrincipalName",
        )
    };
    let http = reqwest::Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| Problem::Auth)?;
    let client = BasicClient::new(ClientId::new(id.to_owned()))
        .set_auth_uri(AuthUrl::new(auth.into()).map_err(|_| Problem::Invalid)?)
        .set_token_uri(TokenUrl::new(token.into()).map_err(|_| Problem::Invalid)?)
        .set_auth_type(AuthType::RequestBody);
    let mut account = if matches!(action, Action::Login) {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|_| Problem::Auth)?;
        let host = if google { "127.0.0.1" } else { "localhost" };
        let port = listener.local_addr().map_err(|_| Problem::Auth)?.port();
        let redirect = RedirectUrl::new(format!("http://{host}:{port}/callback"))
            .map_err(|_| Problem::Auth)?;
        let client = client.clone().set_redirect_uri(redirect);
        let (proof, verifier) = PkceCodeChallenge::new_random_sha256();
        let mut authorize = client
            .authorize_url(CsrfToken::new_random)
            .set_pkce_challenge(proof)
            .add_extra_param("prompt", "consent")
            .add_scopes(scopes(p).iter().map(|s| Scope::new(s.to_string())));
        if google {
            authorize = authorize.add_extra_param("access_type", "offline");
        }
        let (url, csrf) = authorize.url();
        challenge(updates, url.into())?;
        let code = callback(listener, &csrf).await?;
        let token = client
            .exchange_code(code)
            .set_pkce_verifier(verifier)
            .request_async(&http)
            .await
            .map_err(|_| Problem::Auth)?;
        if let Some(granted) = token.scopes() {
            for wanted in &scopes(p)[if google { 2 } else { 3 }..] {
                if !granted
                    .iter()
                    .any(|s| s.as_str().eq_ignore_ascii_case(wanted))
                {
                    return Err(Problem::Admin);
                }
            }
        }
        let user = http
            .get(identity)
            .bearer_auth(token.access_token().secret())
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| Problem::Auth)?
            .json::<serde_json::Value>()
            .await
            .map_err(|_| Problem::Invalid)?;
        let (subject, email) = if google {
            (required(&user, "sub")?, required(&user, "email")?)
        } else {
            (
                required(&user, "id")?,
                required(
                    &user,
                    if user["mail"].is_null() {
                        "userPrincipalName"
                    } else {
                        "mail"
                    },
                )?,
            )
        };
        let expires = now()?.saturating_add(token.expires_in().ok_or(Problem::Invalid)?.as_secs());
        let account = Account {
            client: id.into(),
            subject,
            email,
            token,
            expires,
        };
        account.write(keys, &slot)?;
        account
    } else {
        let Some(bytes) = keys.read(&slot).map_err(|_| Problem::Storage)? else {
            return Ok(State::Off);
        };
        let a: Account =
            serde_json::from_slice(&Zeroizing::new(bytes)).map_err(|_| Problem::Storage)?;
        if a.client != id {
            return Err(Problem::Changed);
        }
        a
    };
    if account.expires <= now()?.saturating_add(60) {
        let Some(refresh) = account.token.refresh_token().cloned() else {
            return Ok(State::Expired);
        };
        let mut token = client
            .exchange_refresh_token(&refresh)
            .request_async(&http)
            .await
            .map_err(|_| Problem::Auth)?;
        if token.refresh_token().is_none() {
            token.set_refresh_token(Some(refresh))
        }
        account.expires =
            now()?.saturating_add(token.expires_in().ok_or(Problem::Invalid)?.as_secs());
        account.token = token;
        account.write(keys, &slot)?;
    }
    if let Action::Save { body, title } = action {
        if expected != &account.view() {
            return Err(Problem::Changed);
        }
        let filename = format!("{title}.md");
        let request = match p {
            Provider::Google => {
                let mut r = [0; 16];
                getrandom::fill(&mut r).map_err(|_| Problem::Save)?;
                let boundary = uuid::Builder::from_random_bytes(r).into_uuid();
                let meta = serde_json::json!({"name":filename});
                let multipart = format!(
                    "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta}\r\n--{boundary}\r\nContent-Type: text/markdown\r\n\r\n{body}\r\n--{boundary}--\r\n"
                );
                http.post("https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart")
                    .header(
                        "Content-Type",
                        format!("multipart/related; boundary={boundary}"),
                    )
                    .body(multipart)
            }
            Provider::OneDrive => {
                let mut url =
                    url::Url::parse("https://graph.microsoft.com/v1.0/me/drive/special/approot:")
                        .map_err(|_| Problem::Invalid)?;
                url.path_segments_mut()
                    .map_err(|_| Problem::Invalid)?
                    .push(&format!("{filename}:"))
                    .push("content");
                url.query_pairs_mut()
                    .append_pair("@microsoft.graph.conflictBehavior", "rename");
                http.put(url)
                    .header("Content-Type", "text/markdown")
                    .body(body)
            }
            _ => return Err(Problem::Invalid),
        };
        let result = request
            .bearer_auth(account.token.access_token().secret())
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| Problem::Save)?;
        required(&result.json().await.map_err(|_| Problem::Save)?, "id")?;
    }
    Ok(account.view())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn callback_only_accepts_the_pending_desktop_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = CsrfToken::new_random();
        let expected = state.secret().clone();
        let task = tokio::spawn(async move { callback(listener, &state).await });
        for code in ["unrelated", &expected] {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            s.write_all(
                format!("GET /callback?code=local&state={code} HTTP/1.1\r\nHost: {addr}\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        }
        let code = timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(code.secret(), "local");
    }
}
