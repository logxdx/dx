//! Sign-in sessions (TorBox device code, AllDebrid PIN, Real-Debrid device code), in memory only, and account checks.
//! Offcloud has no sign-in flow: its key is pasted.
//!
//! The secret half of a session (`device_code`, `check`, Real-Debrid's app secret) stays here and never reaches Kotlin or the screen. A poll
//! that ends in "connected" hands the key to Kotlin once, in the answer of `nativeDebridSignInPoll`; Kotlin saves it
//! and never forwards it. A session lost to a restart is simply started again.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::client::Client;
use super::errors::{DebridCode, DebridError};
use super::tokens::Token;
use super::{alldebrid, realdebrid, torbox, AccountInfo, Plan, Service};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub user_code: String,
    pub verify_url: String,
    pub expires_in_sec: u64,
    pub interval_sec: u64,
}

#[derive(Clone, PartialEq)]
pub enum Polled {
    Waiting,
    Expired,
    /// The key and what the account says about itself.
    Connected { key: String, account: AccountInfo },
}

/// Written by hand so a `{:?}` (a log line, a failed test's panic) never prints the key.
impl std::fmt::Debug for Polled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Polled::Waiting => f.write_str("Waiting"),
            Polled::Expired => f.write_str("Expired"),
            Polled::Connected { account, .. } => f.debug_struct("Connected").field("key", &"[key]").field("account", account).finish(),
        }
    }
}

enum Session {
    TorBox { device_code: String },
    AllDebrid { check: String, pin: String },
    /// Real-Debrid says nothing clear while it waits, so the session keeps its own end time. `creds` holds the app id
    /// and secret once the user approved, so a failed token call after it does not lose them.
    RealDebrid { device_code: String, until: Instant, creds: Option<(String, String)> },
    /// The user approved and the service handed the key over, but the account call after it failed. The key is kept
    /// here (memory only) so the next poll asks for the account again: the device code works once.
    Approved(String),
}

pub struct SignIn {
    client: Arc<Client>,
    sessions: Mutex<HashMap<Service, Session>>,
}

impl SignIn {
    pub fn new(client: Arc<Client>) -> SignIn {
        SignIn { client, sessions: Mutex::new(HashMap::new()) }
    }

    pub async fn start(&self, svc: Service) -> Result<Started, DebridError> {
        match svc {
            Service::TorBox => {
                let d = torbox::parse_device_start(&self.client.call(&torbox::device_start()).await?)?;
                self.sessions.lock().insert(svc, Session::TorBox { device_code: d.device_code });
                Ok(Started { user_code: d.user_code, verify_url: d.verify_url, expires_in_sec: d.expires_in_sec, interval_sec: d.interval_sec })
            }
            Service::AllDebrid => {
                let p = alldebrid::parse_pin_get(&self.client.call(&alldebrid::pin_get()).await?)?;
                self.sessions.lock().insert(svc, Session::AllDebrid { check: p.check, pin: p.pin.clone() });
                Ok(Started { user_code: p.pin, verify_url: p.verify_url, expires_in_sec: p.expires_in_sec, interval_sec: 5 })
            }
            Service::RealDebrid => {
                let d = realdebrid::parse_device_code(&self.client.call(&realdebrid::device_code()).await?)?;
                let until = Instant::now() + Duration::from_secs(d.expires_in_sec);
                self.sessions.lock().insert(svc, Session::RealDebrid { device_code: d.device_code, until, creds: None });
                Ok(Started { user_code: d.user_code, verify_url: d.verify_url, expires_in_sec: d.expires_in_sec, interval_sec: d.interval_sec })
            }
            // Offcloud takes a pasted API key only; the app shows no sign-in button for it.
            Service::Offcloud => Err(DebridError::new(svc, DebridCode::Unknown, None, None)),
        }
    }

    pub async fn poll(&self, svc: Service) -> Result<Polled, DebridError> {
        enum Which {
            T(String),
            A(String, String),
            R { device_code: String, creds: Option<(String, String)> },
            Done(String),
        }
        let session = self.sessions.lock().get(&svc).map(|s| match s {
            Session::TorBox { device_code } => Session::TorBox { device_code: device_code.clone() },
            Session::AllDebrid { check, pin } => Session::AllDebrid { check: check.clone(), pin: pin.clone() },
            Session::RealDebrid { device_code, until, creds } => {
                Session::RealDebrid { device_code: device_code.clone(), until: *until, creds: creds.clone() }
            }
            Session::Approved(k) => Session::Approved(k.clone()),
        });
        let which = match session.as_ref() {
            Some(Session::TorBox { device_code }) => Which::T(device_code.clone()),
            Some(Session::AllDebrid { check, pin }) => Which::A(check.clone(), pin.clone()),
            Some(Session::RealDebrid { until, .. }) if Instant::now() >= *until => {
                self.sessions.lock().remove(&svc);
                return Ok(Polled::Expired);
            }
            Some(Session::RealDebrid { device_code, creds, .. }) => Which::R { device_code: device_code.clone(), creds: creds.clone() },
            Some(Session::Approved(k)) => Which::Done(k.clone()),
            None => return Ok(Polled::Expired),
        };
        let key = match which {
            Which::Done(k) => Some(k),
            Which::T(dc) => match torbox::parse_device_token(&self.client.call(&torbox::device_token(&dc)).await?)? {
                torbox::SignInPoll::Waiting => return Ok(Polled::Waiting),
                torbox::SignInPoll::Expired => None,
                torbox::SignInPoll::Connected(k) => Some(k),
            },
            Which::A(check, pin) => match alldebrid::parse_pin_check(&self.client.call(&alldebrid::pin_check(&check, &pin)).await?)? {
                alldebrid::PinPoll::Waiting => return Ok(Polled::Waiting),
                alldebrid::PinPoll::Expired => None,
                alldebrid::PinPoll::Connected(k) => Some(k),
            },
            Which::R { device_code, creds } => {
                let (id, secret) = match creds {
                    Some(c) => c,
                    None => match realdebrid::parse_credentials(&self.client.call(&realdebrid::device_credentials(&device_code)).await?)? {
                        realdebrid::CredentialsPoll::Waiting => return Ok(Polled::Waiting),
                        realdebrid::CredentialsPoll::Approved { client_id, client_secret } => {
                            if let Some(Session::RealDebrid { creds, .. }) = self.sessions.lock().get_mut(&svc) {
                                *creds = Some((client_id.clone(), client_secret.clone()));
                            }
                            (client_id, client_secret)
                        }
                    },
                };
                let t = realdebrid::parse_token(&self.client.call(&realdebrid::token(&id, &secret, &device_code)).await?)?;
                self.client.rd_remember(&t.refresh_token, &t.access_token, t.expires_in_sec);
                let stored = realdebrid::OAuthKey { client_id: id, client_secret: secret, refresh_token: t.refresh_token };
                Some(stored.encode())
            }
        };
        match key {
            None => {
                self.sessions.lock().remove(&svc);
                Ok(Polled::Expired)
            }
            Some(k) => {
                // The session ends only once the account answered. A timeout or a busy service here must not make the
                // user sign in again: the approved key waits for the next poll.
                self.sessions.lock().insert(svc, Session::Approved(k.clone()));
                match self.client.account(svc, &Token::new(k.clone())).await {
                    Ok(account) => {
                        self.sessions.lock().remove(&svc);
                        Ok(Polled::Connected { key: k, account })
                    }
                    Err(e) => {
                        if e.code == DebridCode::SignIn {
                            self.sessions.lock().remove(&svc);
                        }
                        Err(e)
                    }
                }
            }
        }
    }

    pub fn cancel(&self, svc: Service) {
        self.sessions.lock().remove(&svc);
    }

    /// A pasted key: is it good, and whose account is it? The key is not saved here.
    pub async fn check_key(&self, svc: Service, key: &str) -> Result<AccountInfo, DebridError> {
        self.client.account(svc, &Token::new(key.trim())).await
    }
}

pub fn plan_name(p: Plan) -> &'static str {
    match p {
        Plan::Free => "free",
        Plan::Paid => "paid",
        Plan::Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::super::client::fake::Fake;
    use super::*;

    fn rig() -> (SignIn, Arc<Fake>) {
        let net = Arc::new(Fake::default());
        (SignIn::new(Arc::new(Client::new(net.clone()))), net)
    }

    #[tokio::test]
    async fn torbox_device_code_flow_keeps_the_secret_half_inside() {
        let (s, net) = rig();
        net.on("torbox.device_start", r#"{"success":true,"detail":"ok","data":{"device_code":"dc-secret","code":"123456","interval":5,"expires_in":600,"friendly_verification_url":"tbx.to/d"}}"#);
        let st = s.start(Service::TorBox).await.unwrap();
        assert_eq!(st.user_code, "123456");
        net.on("torbox.device_token", r#"{"success":false,"error":"DEVICE_CODE_NOT_USED","detail":"x","data":null}"#);
        assert_eq!(s.poll(Service::TorBox).await.unwrap(), Polled::Waiting);
        net.on("torbox.device_token", r#"{"success":true,"detail":"ok","data":{"access_token":"KEY-FROM-FIXTURE"}}"#);
        net.on("torbox.user_me", r#"{"success":true,"detail":"ok","data":{"auth_id":"u1","email":"a@b.test","plan":0}}"#);
        match s.poll(Service::TorBox).await.unwrap() {
            Polled::Connected { key, account } => {
                assert_eq!(key, "KEY-FROM-FIXTURE");
                assert_eq!(account.account_id, "u1");
            }
            other => panic!("{other:?}"),
        }
        // The session is gone once it connected.
        assert_eq!(s.poll(Service::TorBox).await.unwrap(), Polled::Expired);
    }

    // M3: the user approved; a failing account call must not make them sign in again.
    #[tokio::test]
    async fn an_account_call_that_fails_keeps_the_approved_key_for_the_next_poll() {
        let (s, net) = rig();
        net.on("torbox.device_start", r#"{"success":true,"detail":"ok","data":{"device_code":"dc-secret","code":"123456","interval":5,"expires_in":600,"friendly_verification_url":"tbx.to/d"}}"#);
        s.start(Service::TorBox).await.unwrap();
        net.on("torbox.device_token", r#"{"success":true,"detail":"ok","data":{"access_token":"KEY-FROM-FIXTURE"}}"#);
        net.fail("torbox.user_me", DebridError::unreachable(Service::TorBox));
        assert!(s.poll(Service::TorBox).await.is_err());
        net.on("torbox.user_me", r#"{"success":true,"detail":"ok","data":{"auth_id":"u1","email":"a@b.test","plan":0}}"#);
        match s.poll(Service::TorBox).await.unwrap() {
            Polled::Connected { key, .. } => assert_eq!(key, "KEY-FROM-FIXTURE"),
            other => panic!("{other:?}"),
        }
        // The device code was used once only.
        assert_eq!(net.count("torbox.device_token"), 1);
    }

    #[tokio::test]
    async fn realdebrid_device_flow_stores_the_refresh_sign_in_not_the_access_token() {
        let (s, net) = rig();
        net.on("realdebrid.device_code", r#"{"device_code":"DC-FIXTURE","user_code":"ABCD1234","interval":5,"expires_in":1800,"verification_url":"https://real-debrid.com/device"}"#);
        let st = s.start(Service::RealDebrid).await.unwrap();
        assert_eq!((st.user_code.as_str(), st.verify_url.as_str()), ("ABCD1234", "https://real-debrid.com/device"));
        net.script.lock().entry("realdebrid.device_credentials").or_default().push_back(Ok(crate::debrid::http::HttpReply {
            status: 403,
            retry_after: None,
            body: r#"{"error":"authorization_pending"}"#.into(),
        }));
        assert_eq!(s.poll(Service::RealDebrid).await.unwrap(), Polled::Waiting);
        net.on("realdebrid.device_credentials", r#"{"client_id":"CID-FIXTURE","client_secret":"SECRET-FIXTURE"}"#);
        // The token call fails once: the next poll must not ask for the app secret again.
        net.fail("realdebrid.token", DebridError::unreachable(Service::RealDebrid));
        assert!(s.poll(Service::RealDebrid).await.is_err());
        net.on("realdebrid.token", r#"{"access_token":"ACCESS-FIXTURE","expires_in":3600,"token_type":"Bearer","refresh_token":"REFRESH-FIXTURE"}"#);
        net.on("realdebrid.user", r#"{"id":7,"username":"fixtureuser","type":"premium","expiration":"2027-01-03T00:00:00.000Z"}"#);
        match s.poll(Service::RealDebrid).await.unwrap() {
            Polled::Connected { key, account } => {
                assert_eq!(key, "rdoauth1:CID-FIXTURE:SECRET-FIXTURE:REFRESH-FIXTURE");
                assert_eq!(account.name, "fixtureuser");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(net.count("realdebrid.device_credentials"), 2);
        // The access token from the sign-in was kept: no refresh before the account call.
        assert_eq!(net.count("realdebrid.token"), 2);
    }

    #[test]
    fn a_connected_poll_never_prints_its_key() {
        let p = Polled::Connected {
            key: "KEY-FROM-FIXTURE".into(),
            account: AccountInfo { account_id: "u1".into(), name: "n".into(), plan: Plan::Paid, premium_until: None, is_trial: false },
        };
        let s = format!("{p:?}");
        assert!(!s.contains("KEY-FROM-FIXTURE") && s.contains("[key]"), "{s}");
    }

    #[tokio::test]
    async fn offcloud_has_no_sign_in_flow() {
        let (s, _net) = rig();
        assert!(s.start(Service::Offcloud).await.is_err());
        assert_eq!(s.poll(Service::Offcloud).await.unwrap(), Polled::Expired);
    }

    #[tokio::test]
    async fn alldebrid_pin_flow_expires() {
        let (s, net) = rig();
        net.on("alldebrid.pin_get", r#"{"status":"success","data":{"pin":"ABCD","check":"c0","expires_in":600,"user_url":"https://alldebrid.com/pin/?pin=ABCD"}}"#);
        assert_eq!(s.start(Service::AllDebrid).await.unwrap().user_code, "ABCD");
        net.on("alldebrid.pin_check", r#"{"status":"error","error":{"code":"PIN_EXPIRED","message":"m"}}"#);
        assert_eq!(s.poll(Service::AllDebrid).await.unwrap(), Polled::Expired);
    }
}
