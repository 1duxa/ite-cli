//! The `_PLUEDITOR_*` web service, and a worker thread that calls it so the
//! interface never blocks. Requests are answered strictly in order.

use std::{
    sync::mpsc::{Receiver, Sender},
    time::Duration,
};

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, Timelike};
use serde_json::{Value, json};
use ureq::{
    Agent,
    http::Response,
    tls::{RootCerts, TlsConfig},
};

use crate::{
    creds::{self, Creds},
    model::{Fields, Task, hhmm, last_day, parse_time},
};

#[derive(Clone, Debug)]
pub enum Error {
    /// Login refused or session expired.
    Auth(String),
    /// Could not reach the service.
    Net(String),
    /// The service answered with an error.
    Server(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Error::Auth(s) | Error::Net(s) | Error::Server(s)) = self;
        f.write_str(s)
    }
}

type Result<T> = std::result::Result<T, Error>;

/// Badge-in and badge-out (СКД) as minutes; no badge-out while still at work.
pub type Badge = (NaiveDate, u16, Option<u16>);

/// Entries with their server ids, and badge times.
pub type MonthData = (Vec<(u64, Fields)>, Vec<Badge>);

#[derive(Clone)]
pub enum OpKind {
    Create(Fields),
    Update(u64, Fields),
    Delete(u64),
}

pub struct Op {
    pub key: u64,
    pub kind: OpKind,
}

pub enum Req {
    Login { creds: Creds, save: bool },
    Tasks,
    Search(String),
    Month(NaiveDate),
    Push(Vec<Op>),
}

pub enum Resp {
    /// User name, and where the password was stored if that was asked for.
    Login(Result<(String, Option<std::result::Result<&'static str, String>>)>),
    Tasks(Result<Vec<Task>>),
    Search(String, Result<Vec<Task>>),
    Month(NaiveDate, Result<MonthData>),
    /// The operation comes back with the server id and value it now has.
    Pushed(Box<Op>, Result<(u64, Fields)>),
    PushDone,
}

pub fn worker(base: String, profile: String, rx: Receiver<Req>, tx: Sender<Resp>) {
    let mut c = Client::new(base);
    for req in rx {
        let resp = match req {
            Req::Login { creds, save } => {
                c.creds = Some(creds.clone());
                Resp::Login(c.login().map(|name| (name, save.then(|| creds::save(&profile, &creds)))))
            }
            Req::Tasks => Resp::Tasks(c.tasks("")),
            Req::Search(q) => {
                let r = c.tasks(&q);
                Resp::Search(q, r)
            }
            Req::Month(m) => Resp::Month(m, c.month(m)),
            Req::Push(ops) => {
                let mut down: Option<Error> = None;
                for op in ops {
                    // After a lost connection the rest would only time out.
                    let r = match &down {
                        Some(e) => Err(e.clone()),
                        None => c.push(&op.kind),
                    };
                    if let Err(e @ (Error::Net(_) | Error::Auth(_))) = &r {
                        down = Some(e.clone());
                    }
                    if tx.send(Resp::Pushed(Box::new(op), r)).is_err() {
                        return;
                    }
                }
                Resp::PushDone
            }
        };
        if tx.send(resp).is_err() {
            return;
        }
    }
}

struct Client {
    agent: Agent,
    base: String,
    creds: Option<Creds>,
    ticket: Option<String>,
}

impl Client {
    fn new(base: String) -> Self {
        let agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            // The ticket must not follow a redirect to another host.
            .max_redirects(0)
            .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
            .build()
            .into();
        Client { agent, base, creds: None, ticket: None }
    }

    fn login(&mut self) -> Result<String> {
        self.ticket = None;
        let creds = self.creds.clone().ok_or_else(|| Error::Auth("Not logged in".into()))?;
        let r = self
            .agent
            .post(format!("{}/ws/api/LOGIN", self.base))
            .header("Accept", "application/json")
            .send_json(json!({ "login": creds.login, "password": creds.password }));
        let v = read(r)?;
        if v["Success"] != Value::Bool(true) {
            // Forget it, so a wrong password is never retried on its own.
            self.creds = None;
            return Err(Error::Auth("Wrong login or password".into()));
        }
        match text(&v, &["Ticket"]) {
            t if t.is_empty() => Err(Error::Server("Login reply has no ticket".into())),
            t => {
                self.ticket = Some(t);
                Ok(text(&v, &["UserName"]))
            }
        }
    }

    /// Run a call with a ticket, renewing an expired one once.
    fn authed(&mut self, call: impl Fn(&Agent, &str, &str) -> Result<Value>) -> Result<Value> {
        let fresh = self.ticket.is_none();
        if fresh {
            self.login()?;
        }
        let run = |c: &Self| call(&c.agent, &c.base, c.ticket.as_deref().unwrap_or_default());
        match run(self) {
            Err(Error::Auth(_)) if !fresh => {
                self.login()?;
                run(self)
            }
            r => r,
        }
    }

    fn list(&mut self, api: &str, query: &[(&str, String)]) -> Result<Vec<Value>> {
        let v = self.authed(|agent, base, ticket| {
            let mut r = agent
                .get(format!("{base}/ws/api/{api}"))
                .header("Accept", "application/json")
                .header("Ticket", ticket);
            for (k, v) in query {
                r = r.query(k, v);
            }
            let v = read(r.call())?;
            // An expired ticket may come back as 200 with an error object;
            // renewing it is harmless for a read.
            if v.is_array() { Ok(v) } else { Err(Error::Auth(message(&v))) }
        });
        match v {
            Ok(Value::Array(a)) => Ok(a),
            Ok(_) => Ok(vec![]),
            // Still refused with a fresh ticket: not a password problem.
            Err(Error::Auth(m)) if self.creds.is_some() => Err(Error::Server(m)),
            Err(e) => Err(e),
        }
    }

    fn tasks(&mut self, q: &str) -> Result<Vec<Task>> {
        let rows = self.list("_PLUEDITOR_GETPLD", &[("q", q.into()), ("kpld", "0".into())])?;
        Ok(rows
            .iter()
            .map(|v| Task {
                kpld: number(v, &["kpld"]),
                name: text(v, &["npld", "name", "text"]),
                obj: text(v, &["pldObjCode", "objCode"]),
                kzaj: text(v, &["pldKzaj", "kzajCode"]),
                comment: text(v, &["comment1", "comment"]),
                kitt: kitt(v),
            })
            .filter(|t| t.kpld != 0)
            .collect())
    }

    fn month(&mut self, first: NaiveDate) -> Result<MonthData> {
        let range = [("dateFrom", first.to_string()), ("dateTo", last_day(first).to_string())];
        let entries = self.list("_PLUEDITOR_GET", &range)?.iter().filter_map(entry).collect();
        // Badge times only improve defaults; the log must load without them.
        let badges = self.list("_PLUEDITOR_GETSKD", &range).unwrap_or_default();
        Ok((entries, badges.iter().filter_map(badge).collect()))
    }

    fn push(&mut self, op: &OpKind) -> Result<(u64, Fields)> {
        let (api, id, fields) = match op {
            OpKind::Create(f) => ("ADD", 0, f.clone()),
            OpKind::Update(id, f) => ("UPD", *id, f.clone()),
            OpKind::Delete(id) => ("DEL", *id, Fields::default()),
        };
        let mut record = json!({
            "time_from": hhmm(fields.from), "time_to": hhmm(fields.to),
            "date": fields.date.to_string(), "kpld": fields.kpld,
            "description": fields.desc, "objCode": fields.obj,
            "kzajCode": fields.kzaj, "placeWork": fields.place,
        });
        if id != 0 {
            record["id"] = id.into();
        }
        if let Some(kitt) = &fields.kitt {
            record["KITT"] = kitt.as_str().into();
        }
        let v = self.authed(|agent, base, ticket| {
            let r = agent
                .post(format!("{base}/ws/api/_PLUEDITOR_{api}"))
                .header("Accept", "application/json")
                .header("Ticket", ticket);
            read(if api == "DEL" {
                r.query("Id", id.to_string()).send_empty()
            } else {
                r.send_json(json!({ "Record": record }))
            })
        })?;
        if field(&v, &["Success"]) != Some(&Value::Bool(true)) {
            return Err(Error::Server(message(&v)));
        }
        let mut fields = fields;
        let codes = v.get("PluObj").unwrap_or(&v);
        for (slot, name) in [(&mut fields.obj, "objCode"), (&mut fields.kzaj, "kzajCode")] {
            let code = text(codes, &[name]);
            if !code.is_empty() {
                *slot = code;
            }
        }
        // What was stored, so that an ignored pricing type gets noticed.
        fields.kitt = kitt(codes);
        match (api, number(&v, &["Id"])) {
            ("ADD", 0) => Err(Error::Server("Server did not return an id".into())),
            ("ADD", new) => Ok((new, fields)),
            _ => Ok((id, fields)),
        }
    }
}

fn read(r: std::result::Result<Response<ureq::Body>, ureq::Error>) -> Result<Value> {
    let net = |e: ureq::Error| {
        Error::Net(format!("Server unreachable, check the VPN or office network ({e})"))
    };
    let mut resp = r.map_err(net)?;
    let status = resp.status();
    let body = resp.body_mut().read_to_string().map_err(net)?;
    if matches!(status.as_u16(), 401 | 403) {
        return Err(Error::Auth(format!("Access denied (HTTP {status})")));
    }
    // A network gateway answers with its own page, with status 200.
    if let Some((_, rest)) = body.split_once("window.location=\"") {
        let url = rest.split(['"', '?']).next().unwrap_or_default();
        return Err(Error::Net(format!("Your network wants a browser sign-in first: {url}")));
    }
    match serde_json::from_str::<Value>(&body) {
        Ok(v) if status.is_success() => Ok(v),
        Ok(v) => Err(Error::Server(format!("{} (HTTP {status})", message(&v)))),
        Err(_) => Err(Error::Server(format!("Unexpected reply, not JSON (HTTP {status})"))),
    }
}

/// The service is not consistent about letter case in field names.
fn field<'a>(v: &'a Value, names: &[&str]) -> Option<&'a Value> {
    let map = v.as_object()?;
    names.iter().find_map(|n| {
        map.iter().find(|(k, v)| k.eq_ignore_ascii_case(n) && !v.is_null()).map(|(_, v)| v)
    })
}

fn text(v: &Value, names: &[&str]) -> String {
    match field(v, names) {
        Some(Value::String(s)) => s.replace("\r\n", "\n").trim().to_string(),
        Some(v @ (Value::Number(_) | Value::Bool(_))) => v.to_string(),
        _ => String::new(),
    }
}

fn kitt(v: &Value) -> Option<String> {
    field(v, &["kitt"]).map(|_| text(v, &["kitt"]))
}

fn number(v: &Value, names: &[&str]) -> u64 {
    match field(v, names) {
        Some(Value::Number(n)) => n.as_u64().or(n.as_f64().map(|f| f as u64)).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn message(v: &Value) -> String {
    match text(v, &["MessageError", "error", "message"]) {
        m if m.is_empty() => "The server refused without a reason".into(),
        m => m,
    }
}

fn entry(v: &Value) -> Option<(u64, Fields)> {
    let time = |names: &[&str]| parse_time(text(v, names).get(..5)?);
    let id = number(v, &["id"]);
    let fields = Fields {
        date: text(v, &["date"]).get(..10)?.parse().ok()?,
        from: time(&["time_from", "timeFrom"])?,
        to: time(&["time_to", "timeTo"])?,
        kpld: number(v, &["kpld"]),
        obj: text(v, &["objCode"]),
        kzaj: text(v, &["kzajCode"]),
        desc: text(v, &["description"]),
        place: text(v, &["placeWork", "place_work"]),
        kitt: kitt(v),
    };
    (id != 0).then_some((id, fields))
}

fn badge(v: &Value) -> Option<Badge> {
    let at = |names: &[&str]| -> Option<NaiveDateTime> {
        let s = text(v, names);
        DateTime::parse_from_rfc3339(&s)
            .map(|d| d.with_timezone(&Local).naive_local())
            .ok()
            .or_else(|| NaiveDateTime::parse_from_str(s.get(..16)?, "%Y-%m-%dT%H:%M").ok())
    };
    // The server sends year 1 for a time that has not come yet.
    let real = |d: &NaiveDateTime| d.year() > 1;
    let from = at(&["DateFrom", "from"]).filter(real)?;
    let to = at(&["DateTo", "to"]).filter(real);
    let minute = |d: NaiveDateTime| (d.hour() * 60 + d.minute()) as u16;
    Some((from.date(), minute(from), to.map(minute)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rows_in_any_letter_case() {
        let v = json!({"Id": "12", "Date": "2026-12-01", "Time_From": "09:00", "time_to": "10:30",
            "KPLD": 5, "description": "a\r\nb", "placeWork": null});
        let (id, f) = entry(&v).unwrap();
        assert_eq!((id, f.from, f.to, f.kpld, f.desc.as_str()), (12, 540, 630, 5, "a\nb"));
        assert!(entry(&json!({"id": 1, "date": "bad"})).is_none());
    }

    #[test]
    fn reads_badge_times() {
        let v = json!({"DateFrom": "2026-12-01T08:55:10", "DateTo": "2026-12-01T18:01:00"});
        assert_eq!(badge(&v).unwrap(), ("2026-12-01".parse().unwrap(), 535, Some(1081)));
        let v = json!({"DateFrom": "2026-12-01T08:55:10", "DateTo": "0001-01-01T00:00:00"});
        assert_eq!(badge(&v).unwrap().2, None);
        assert!(badge(&json!({"DateFrom": "0001-01-01T00:00:00", "DateTo": "0001-01-01T00:00:00"})).is_none());
    }
}
