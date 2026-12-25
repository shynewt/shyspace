//! A stand-in for the part of Cloudflare's API that setting up storage
//! calls. It answers as the real one was seen to in December 2026, and
//! hands the keys it makes to the stand-in for R2.

use std::sync::{Arc, Mutex, MutexGuard};

use aws_lc_rs::digest::{SHA256, digest};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use super::r2::R2;

pub const ACCOUNT: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
pub const CODE: &str = "cfat_the-secret-setup-code";
/// The stand-in's clock, whatever this device's says.
const NOW: &str = "Fri, 25 Dec 2026 10:39:20 GMT";
pub const IN_AN_HOUR: &str = "2026-12-25T11:39:20Z";
pub const CODE_ID: &str = "c0dec0dec0dec0dec0dec0dec0dec0de";
const READ_AND_WRITE: &str = "aaaa";
const READ: &str = "bbbb";

#[derive(Clone, Debug)]
pub struct Call {
    pub method: String,
    pub path: String,
}

/// What goes wrong with the first call whose `METHOD /path` ends with `call`.
struct Fault {
    call: String,
    kind: FaultKind,
}

pub enum FaultKind {
    /// It is done, but the answer never arrives.
    LostAnswer,
    /// It isn't done, and this is the whole answer.
    Answer(String),
}

#[derive(Default)]
pub struct State {
    pub account: String,
    pub code_rights: Vec<&'static str>,
    pub code_expiry: Option<String>,
    pub is_code_there: bool,
    pub bucket: Option<(String, Option<String>)>,
    pub locked_folders: Vec<String>,
    /// Id, and what was asked for.
    pub keys: Vec<(String, Value)>,
    /// Every secret given out, which no message may show.
    pub secrets: Vec<String>,
    pub calls: Vec<Call>,
    faults: Vec<Fault>,
}

impl State {
    fn can_manage_tokens(&self) -> bool {
        self.code_rights.contains(&"Account API Tokens Write")
    }
}

#[derive(Clone)]
pub struct CloudflareApi {
    state: Arc<Mutex<State>>,
    r2: R2,
    pub address: String,
}

/// An HTTP answer with a JSON body.
pub fn answer(status: &str, body: &Value) -> String {
    let body = body.to_string();
    format!(
        "HTTP/1.1 {status}\r\nDate: {NOW}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

pub fn refusal(status: &str, code: i64, message: &str) -> String {
    let body = json!({ "success": false, "errors": [{ "code": code, "message": message }], "result": null });
    answer(status, &body)
}

fn done(result: &Value) -> String {
    answer(
        "200 OK",
        &json!({ "success": true, "errors": [], "result": result }),
    )
}

impl CloudflareApi {
    pub async fn start(r2: &R2) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = Self {
            state: Arc::new(Mutex::new(State {
                account: ACCOUNT.into(),
                code_rights: vec!["Account API Tokens Write", "Workers R2 Storage Write"],
                is_code_there: true,
                ..State::default()
            })),
            r2: r2.clone(),
            address: format!("http://{}", listener.local_addr().unwrap()),
        };
        let serving = api.clone();
        tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                serving.serve(socket).await;
            }
        });
        api
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn fail_once(&self, call: &str, kind: FaultKind) {
        self.state().faults.push(Fault {
            call: call.into(),
            kind,
        });
    }

    async fn serve(&self, mut socket: TcpStream) {
        let mut request = Vec::new();
        let (head, mut body) = loop {
            let mut chunk = [0; 4096];
            let read = socket.read(&mut chunk).await.unwrap();
            if read == 0 {
                return;
            }
            request.extend_from_slice(&chunk[..read]);
            if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8(request[..end].to_vec()).unwrap();
                break (head, request[end + 4..].to_vec());
            }
        };
        let header = |name: &str| {
            head.lines().skip(1).find_map(|line| {
                let (key, value) = line.split_once(": ")?;
                key.eq_ignore_ascii_case(name).then(|| value.to_owned())
            })
        };
        let length: usize = header("content-length").map_or(0, |length| length.parse().unwrap());
        while body.len() < length {
            let mut chunk = [0; 4096];
            let read = socket.read(&mut chunk).await.unwrap();
            body.extend_from_slice(&chunk[..read]);
        }
        let mut words = head.split(' ');
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        let reply = self.reply(
            method,
            path,
            header("authorization").as_deref(),
            header("cf-r2-jurisdiction"),
            &serde_json::from_slice(&body).unwrap_or(Value::Null),
        );
        if let Some(reply) = reply {
            // A client that has read enough may hang up first.
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    }

    /// The answer, or none for one that gets lost.
    fn reply(
        &self,
        method: &str,
        path: &str,
        authorization: Option<&str>,
        jurisdiction: Option<String>,
        body: &Value,
    ) -> Option<String> {
        let mut state = self.state();
        state.calls.push(Call {
            method: method.into(),
            path: path.into(),
        });
        let call = format!("{method} {path}");
        let fault = state.faults.iter().position(|fault| call.ends_with(&fault.call));
        let fault = fault.map(|index| state.faults.remove(index).kind);
        if let Some(FaultKind::Answer(answer)) = fault {
            return Some(answer);
        }
        if !state.is_code_there || authorization != Some(&format!("Bearer {CODE}")) {
            return Some(refusal("401 Unauthorized", 1000, "Invalid API Token"));
        }
        let answer = self.act(&mut state, method, path, jurisdiction, body);
        (!matches!(fault, Some(FaultKind::LostAnswer))).then_some(answer)
    }

    fn act(
        &self,
        state: &mut State,
        method: &str,
        path: &str,
        jurisdiction: Option<String>,
        body: &Value,
    ) -> String {
        if path == "/accounts" {
            return done(&json!([{ "id": state.account }]));
        }
        let path = path.split('?').next().unwrap();
        let path = path.strip_prefix(&format!("/accounts/{ACCOUNT}")).unwrap();
        let own = format!("/tokens/{CODE_ID}");
        match (method, path) {
            ("GET", "/tokens/verify") => done(&json!({ "id": CODE_ID, "status": "active" })),
            (_, path) if path == own && !state.can_manage_tokens() => {
                refusal("403 Forbidden", 9109, "Unauthorized to access requested resource")
            }
            ("GET", path) if path == own => done(&own_token(state)),
            ("PUT", path) if path == own => {
                assert_eq!(body["policies"][0]["permission_groups"][0]["id"], "right-0");
                assert_eq!(body["condition"], json!({ "request_ip": {} }));
                state.code_expiry = body["expires_on"].as_str().map(str::to_owned);
                done(&own_token(state))
            }
            ("DELETE", path) if path == own => {
                state.is_code_there = false;
                done(&json!({ "id": CODE_ID }))
            }
            ("GET", "/tokens/permission_groups") => done(&json!([
                { "id": READ_AND_WRITE, "name": "Workers R2 Storage Bucket Item Write" },
                { "id": READ, "name": "Workers R2 Storage Bucket Item Read" },
            ])),
            ("GET", "/tokens") => {
                let keys = state
                    .keys
                    .iter()
                    .map(|(id, key)| json!({ "id": id, "name": key["name"] }));
                done(&keys.collect())
            }
            ("POST", "/tokens") => self.make_key(state, body),
            ("DELETE", path) if path.starts_with("/tokens/") => {
                let id = path.trim_start_matches("/tokens/");
                state.keys.retain(|(key, _)| key != id);
                self.r2.delete_key(id);
                done(&json!({ "id": id }))
            }
            ("POST", "/r2/buckets") => {
                if state.bucket.is_some() {
                    return refusal("409 Conflict", 10_004, "The bucket already exists.");
                }
                let name = body["name"].as_str().unwrap().to_owned();
                let place = jurisdiction
                    .as_ref()
                    .map_or(String::new(), |place| format!(".{place}"));
                self.r2
                    .move_to(format!("{ACCOUNT}{place}.r2.cloudflarestorage.com"), name.clone());
                state.bucket = Some((name, jurisdiction));
                done(&json!({}))
            }
            ("PUT", path) if path.ends_with("/lock") && state.bucket.is_none() => {
                refusal("404 Not Found", 10_006, "The specified bucket does not exist.")
            }
            ("PUT", path) if path.ends_with("/lock") => {
                let rules = body["rules"].as_array().unwrap();
                assert!(
                    rules
                        .iter()
                        .all(|rule| rule["condition"]["type"] == "Indefinite" && rule["enabled"] == true)
                );
                let folders = rules.iter().map(|rule| rule["prefix"].as_str().unwrap().into());
                state.locked_folders = folders.collect();
                done(&json!({}))
            }
            ("DELETE", path) if path.starts_with("/r2/buckets/") && self.has_objects() => refusal(
                "409 Conflict",
                10_008,
                "The bucket you tried to delete is not empty",
            ),
            ("DELETE", path) if path.starts_with("/r2/buckets/") => match state.bucket.take() {
                Some(bucket) => {
                    assert_eq!(jurisdiction, bucket.1);
                    done(&json!({}))
                }
                None => refusal("404 Not Found", 10_006, "The specified bucket does not exist."),
            },
            other => panic!("the setup never needs {other:?}"),
        }
    }

    fn has_objects(&self) -> bool {
        // Kept in memory, so listing them never waits.
        !futures_lite::future::block_on(self.r2.everything()).is_empty()
    }

    fn make_key(&self, state: &mut State, body: &Value) -> String {
        let id = hex::encode(rand::random::<[u8; 16]>());
        let value = format!("cfat_{}", hex::encode(rand::random::<[u8; 16]>()));
        let secret = hex::encode(digest(&SHA256, value.as_bytes()));
        let can_write = body["policies"][0]["permission_groups"][0]["id"] == READ_AND_WRITE;
        self.r2.add_key(&id, secret.clone(), can_write);
        state.keys.push((id.clone(), body.clone()));
        state.secrets.extend([value.clone(), secret]);
        done(&json!({ "id": id, "value": value }))
    }
}

fn own_token(state: &State) -> Value {
    let rights = state.code_rights.iter().enumerate();
    let groups: Vec<Value> = rights
        .map(|(index, name)| json!({ "id": format!("right-{index}"), "name": name }))
        .collect();
    json!({
        "id": CODE_ID,
        "name": "shyspace setup",
        "expires_on": state.code_expiry,
        "condition": { "request_ip": {} },
        "policies": [{
            "effect": "allow",
            "permission_groups": groups,
            "resources": { format!("com.cloudflare.api.account.{ACCOUNT}"): "*" },
        }],
    })
}
