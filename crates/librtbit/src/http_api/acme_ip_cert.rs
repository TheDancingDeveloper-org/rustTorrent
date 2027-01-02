use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use arc_swap::ArcSwap;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dashmap::DashMap;
use openssl::ec::{EcGroup, EcKey};
use openssl::ecdsa::EcdsaSig;
use openssl::hash::MessageDigest;
use openssl::nid::Nid;
use openssl::pkey::{PKey, Private};
use openssl::sign::Signer;
use openssl::x509::extension::SubjectAlternativeName;
use openssl::x509::{X509, X509NameBuilder, X509ReqBuilder};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tracing::{info, warn};

use crate::session_persistence::{AcmeIpCertSettings, DEFAULT_ACME_DIRECTORY_URL};

/// Renew short-lived IP certs (~160 hours / 6.6 days) when fewer than 48 hours remain.
const RENEW_BEFORE_SECS: u64 = 48 * 60 * 60;
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
const POLL_ATTEMPTS: usize = 30;
const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AcmeCertState {
    Disabled,
    Pending,
    Active,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcmeCertStatus {
    pub state: AcmeCertState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl Default for AcmeCertStatus {
    fn default() -> Self {
        Self {
            state: AcmeCertState::Disabled,
            ip_address: None,
            expires_at: None,
            last_error: None,
        }
    }
}

/// Manages Let's Encrypt short-lived IP address certificates, HTTP-01 challenges,
/// and hot-reloading the TLS identity for the HTTP API listener.
pub struct AcmeManager {
    state_dir: PathBuf,
    challenges: Arc<DashMap<String, String>>,
    identity: Arc<ArcSwap<Option<native_tls::Identity>>>,
    status: RwLock<AcmeCertStatus>,
    notify: Notify,
}

impl AcmeManager {
    pub fn new(state_dir: PathBuf) -> Arc<Self> {
        let mgr = Arc::new(Self {
            state_dir,
            challenges: Arc::new(DashMap::new()),
            identity: Arc::new(ArcSwap::from_pointee(None)),
            status: RwLock::new(AcmeCertStatus::default()),
            notify: Notify::new(),
        });
        // Best-effort load of any existing valid certificate from disk on startup.
        if let Err(err) = mgr.try_load_existing_cert() {
            warn!("acme_ip_cert: failed to load existing certificate: {err:#}");
        }
        mgr
    }

    pub fn identity_handle(&self) -> Arc<ArcSwap<Option<native_tls::Identity>>> {
        self.identity.clone()
    }

    pub fn challenge_response(&self, token: &str) -> Option<String> {
        self.challenges.get(token).map(|v| v.value().clone())
    }

    pub fn status(&self) -> AcmeCertStatus {
        self.status.read().clone()
    }

    /// Wake the background manager immediately (e.g., after settings are saved).
    pub fn trigger(&self) {
        self.notify.notify_one();
    }

    fn cert_dir(&self) -> PathBuf {
        self.state_dir.join("acme")
    }

    fn account_key_path(&self) -> PathBuf {
        self.cert_dir().join("account.pem")
    }

    fn fullchain_path(&self) -> PathBuf {
        self.cert_dir().join("fullchain.pem")
    }

    fn privkey_path(&self) -> PathBuf {
        self.cert_dir().join("privkey.pem")
    }

    fn try_load_existing_cert(&self) -> Result<()> {
        let fullchain_path = self.fullchain_path();
        let privkey_path = self.privkey_path();
        if !fullchain_path.exists() || !privkey_path.exists() {
            return Ok(());
        }
        let fullchain = std::fs::read(&fullchain_path)
            .with_context(|| format!("reading {}", fullchain_path.display()))?;
        let privkey = std::fs::read(&privkey_path)
            .with_context(|| format!("reading {}", privkey_path.display()))?;

        let cert = X509::from_pem(&fullchain).context("parsing existing certificate PEM")?;
        let expires_at = x509_not_after_unix(&cert);
        let id = native_tls::Identity::from_pkcs8(&fullchain, &privkey)
            .context("building TLS identity from existing PEM files")?;
        self.identity.store(Arc::new(Some(id)));
        *self.status.write() = AcmeCertStatus {
            state: AcmeCertState::Active,
            ip_address: None,
            expires_at,
            last_error: None,
        };
        info!("acme_ip_cert: loaded existing TLS certificate from disk");
        Ok(())
    }

    fn set_status(&self, status: AcmeCertStatus) {
        *self.status.write() = status;
    }

    fn cert_needs_renewal(&self, expected_ip: IpAddr) -> bool {
        let fullchain_path = self.fullchain_path();
        let privkey_path = self.privkey_path();
        let Ok(fullchain) = std::fs::read(&fullchain_path) else {
            return true;
        };
        if !privkey_path.exists() {
            return true;
        }
        let Ok(cert) = X509::from_pem(&fullchain) else {
            return true;
        };
        // Check SAN contains the requested IP address.
        let has_ip = cert
            .subject_alt_names()
            .map(|sans| {
                sans.iter().any(|name| {
                    name.ipaddress()
                        .and_then(bytes_to_ip)
                        .is_some_and(|ip| ip == expected_ip)
                })
            })
            .unwrap_or(false);
        if !has_ip {
            return true;
        }
        let Some(expires_at) = x509_not_after_unix(&cert) else {
            return true;
        };
        let now = now_unix();
        expires_at.saturating_sub(now) < RENEW_BEFORE_SECS
    }

    /// Background task that keeps the Let's Encrypt short-lived IP certificate
    /// issued and renewed whenever enabled in session settings.
    pub async fn run(
        self: Arc<Self>,
        get_settings: impl Fn() -> AcmeIpCertSettings + Send + Sync + 'static,
    ) {
        loop {
            let settings = get_settings();
            if !settings.enabled {
                self.identity.store(Arc::new(None));
                self.set_status(AcmeCertStatus::default());
            } else {
                match self.ensure_certificate(&settings).await {
                    Ok(()) => {}
                    Err(err) => {
                        let msg = format!("{err:#}");
                        warn!("acme_ip_cert: issuance/renewal failed: {msg}");
                        self.set_status(AcmeCertStatus {
                            state: AcmeCertState::Error,
                            ip_address: settings.ip_address.clone(),
                            expires_at: self.status().expires_at,
                            last_error: Some(msg),
                        });
                    }
                }
            }

            tokio::select! {
                _ = self.notify.notified() => {},
                _ = tokio::time::sleep(CHECK_INTERVAL) => {},
            }
        }
    }

    async fn ensure_certificate(&self, settings: &AcmeIpCertSettings) -> Result<()> {
        settings.validate().map_err(|e| anyhow::anyhow!(e))?;
        let ip_str = settings
            .ip_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .context("ip_address is required when ACME IP certificate is enabled")?;
        let ip: IpAddr = ip_str.parse().context("invalid ip_address")?;

        if !self.cert_needs_renewal(ip) {
            if self.identity.load().is_none() {
                self.try_load_existing_cert()?;
            }
            if let Ok(fullchain) = std::fs::read(self.fullchain_path())
                && let Ok(cert) = X509::from_pem(&fullchain)
            {
                self.set_status(AcmeCertStatus {
                    state: AcmeCertState::Active,
                    ip_address: Some(ip.to_string()),
                    expires_at: x509_not_after_unix(&cert),
                    last_error: None,
                });
            }
            return Ok(());
        }

        if settings.challenge_type.trim() != "http-01" {
            bail!(
                "only http-01 automatic issuance is currently supported (got \"{}\")",
                settings.challenge_type
            );
        }

        self.set_status(AcmeCertStatus {
            state: AcmeCertState::Pending,
            ip_address: Some(ip.to_string()),
            expires_at: self.status().expires_at,
            last_error: None,
        });

        let directory_url = settings
            .directory_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_ACME_DIRECTORY_URL);

        info!(%ip, %directory_url, profile = %settings.profile, "acme_ip_cert: requesting short-lived IP certificate");

        let client = AcmeIpCertSettings::build_http_client()
            .context("building HTTP/1.1 client for ACME")?;

        // 1. Fetch ACME directory.
        let dir: AcmeDirectory = client
            .get(directory_url)
            .send()
            .await
            .context("fetching ACME directory")?
            .error_for_status()
            .context("ACME directory returned error")?
            .json()
            .await
            .context("parsing ACME directory JSON")?;

        // 2. Load or generate persistent ES256 account key.
        let account_key = load_or_create_account_key(&self.account_key_path())?;
        let jwk = ec_jwk_json(&account_key)?;
        let jwk_thumbprint = compute_jwk_thumbprint(&jwk)?;

        // 3. Get initial Replay-Nonce.
        let mut nonce = fetch_nonce(&client, &dir.new_nonce).await?;

        // 4. Register/fetch ACME account.
        let mut acct_payload = serde_json::json!({
            "termsOfServiceAgreed": true,
        });
        if let Some(email) = settings
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let contact = if email.starts_with("mailto:") {
                email.to_owned()
            } else {
                format!("mailto:{email}")
            };
            acct_payload["contact"] = serde_json::json!([contact]);
        }

        let acct_jws = sign_jws_jwk(&account_key, &jwk, &dir.new_account, &nonce, Some(&acct_payload))?;
        let acct_resp = client
            .post(&dir.new_account)
            .header("Content-Type", "application/jose+json")
            .body(acct_jws)
            .send()
            .await
            .context("creating ACME account")?;
        nonce = take_nonce(&acct_resp, &client, &dir.new_nonce).await?;
        let account_url = acct_resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        if !acct_resp.status().is_success() {
            let status = acct_resp.status();
            let body = acct_resp.text().await.unwrap_or_default();
            bail!("ACME newAccount failed ({status}): {body}");
        }
        let account_url = account_url.context("ACME newAccount response missing Location header")?;

        // 5. Create NewOrder with `type: "ip"` and `profile: "shortlived"`.
        let order_payload = settings
            .build_new_order_payload()
            .map_err(|e| anyhow::anyhow!(e))?;
        let order_jws = sign_jws_kid(
            &account_key,
            &account_url,
            &dir.new_order,
            &nonce,
            Some(&order_payload),
        )?;
        let order_resp = client
            .post(&dir.new_order)
            .header("Content-Type", "application/jose+json")
            .body(order_jws)
            .send()
            .await
            .context("creating ACME order")?;
        nonce = take_nonce(&order_resp, &client, &dir.new_nonce).await?;
        let order_url = order_resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        if !order_resp.status().is_success() {
            let status = order_resp.status();
            let body = order_resp.text().await.unwrap_or_default();
            bail!("ACME newOrder failed ({status}): {body}");
        }
        let order_url = order_url.context("ACME newOrder response missing Location header")?;
        let mut order: AcmeOrder = order_resp
            .json()
            .await
            .context("parsing ACME newOrder JSON")?;

        // 6. Start temporary HTTP-01 challenge listener on port 80 (best-effort if already handled by proxy).
        let _port80_guard = start_http01_listener(self.challenges.clone()).await;

        let mut tokens_to_clear = Vec::new();
        for authz_url in &order.authorizations {
            let authz_jws = sign_jws_kid(&account_key, &account_url, authz_url, &nonce, None)?;
            let authz_resp = client
                .post(authz_url)
                .header("Content-Type", "application/jose+json")
                .body(authz_jws)
                .send()
                .await
                .context("fetching ACME authorization")?;
            nonce = take_nonce(&authz_resp, &client, &dir.new_nonce).await?;
            if !authz_resp.status().is_success() {
                let status = authz_resp.status();
                let body = authz_resp.text().await.unwrap_or_default();
                clear_tokens(&self.challenges, &tokens_to_clear);
                bail!("ACME authorization fetch failed ({status}): {body}");
            }
            let authz: AcmeAuthorization = authz_resp
                .json()
                .await
                .context("parsing ACME authorization JSON")?;
            if authz.status == "valid" {
                continue;
            }
            let chal = authz
                .challenges
                .iter()
                .find(|c| c.challenge_type == "http-01")
                .context("ACME authorization did not offer http-01 challenge")?;
            let key_auth = format!("{}.{}", chal.token, jwk_thumbprint);
            self.challenges.insert(chal.token.clone(), key_auth);
            tokens_to_clear.push(chal.token.clone());

            // Tell ACME server to validate the challenge.
            let empty = serde_json::json!({});
            let chal_jws =
                sign_jws_kid(&account_key, &account_url, &chal.url, &nonce, Some(&empty))?;
            let chal_resp = client
                .post(&chal.url)
                .header("Content-Type", "application/jose+json")
                .body(chal_jws)
                .send()
                .await
                .context("triggering ACME http-01 challenge")?;
            nonce = take_nonce(&chal_resp, &client, &dir.new_nonce).await?;
            if !chal_resp.status().is_success() {
                let status = chal_resp.status();
                let body = chal_resp.text().await.unwrap_or_default();
                clear_tokens(&self.challenges, &tokens_to_clear);
                bail!("ACME challenge trigger failed ({status}): {body}");
            }
        }

        // 7. Poll order until ready (or valid).
        let poll_result = async {
            for _ in 0..POLL_ATTEMPTS {
                if order.status == "ready" || order.status == "valid" {
                    return Ok(());
                }
                if order.status == "invalid" {
                    bail!("ACME order became invalid during validation");
                }
                tokio::time::sleep(POLL_INTERVAL).await;
                let jws = sign_jws_kid(&account_key, &account_url, &order_url, &nonce, None)?;
                let resp = client
                    .post(&order_url)
                    .header("Content-Type", "application/jose+json")
                    .body(jws)
                    .send()
                    .await
                    .context("polling ACME order status")?;
                nonce = take_nonce(&resp, &client, &dir.new_nonce).await?;
                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    bail!("ACME order poll failed ({status}): {body}");
                }
                order = resp.json().await.context("parsing ACME order poll JSON")?;
            }
            bail!("timed out waiting for ACME order to become ready (last status: {})", order.status)
        }
        .await;

        clear_tokens(&self.challenges, &tokens_to_clear);
        drop(_port80_guard);
        poll_result?;

        // 8. Generate EC P-256 certificate key + IP-SAN CSR and finalize order.
        let (cert_key_pem, csr_der) = generate_ip_cert_key_and_csr(ip)?;
        if order.status == "ready" {
            let fin_payload = serde_json::json!({
                "csr": URL_SAFE_NO_PAD.encode(&csr_der),
            });
            let fin_jws = sign_jws_kid(
                &account_key,
                &account_url,
                &order.finalize,
                &nonce,
                Some(&fin_payload),
            )?;
            let fin_resp = client
                .post(&order.finalize)
                .header("Content-Type", "application/jose+json")
                .body(fin_jws)
                .send()
                .await
                .context("finalizing ACME order")?;
            nonce = take_nonce(&fin_resp, &client, &dir.new_nonce).await?;
            if !fin_resp.status().is_success() {
                let status = fin_resp.status();
                let body = fin_resp.text().await.unwrap_or_default();
                bail!("ACME finalize failed ({status}): {body}");
            }
            order = fin_resp
                .json()
                .await
                .context("parsing ACME finalize JSON")?;
        }

        // 9. Poll order until valid and certificate URL is ready.
        for _ in 0..POLL_ATTEMPTS {
            if order.status == "valid" && order.certificate.is_some() {
                break;
            }
            if order.status == "invalid" {
                bail!("ACME order became invalid after finalize");
            }
            tokio::time::sleep(POLL_INTERVAL).await;
            let jws = sign_jws_kid(&account_key, &account_url, &order_url, &nonce, None)?;
            let resp = client
                .post(&order_url)
                .header("Content-Type", "application/jose+json")
                .body(jws)
                .send()
                .await
                .context("polling ACME order after finalize")?;
            nonce = take_nonce(&resp, &client, &dir.new_nonce).await?;
            order = resp
                .json()
                .await
                .context("parsing ACME order JSON after finalize")?;
        }

        let cert_url = order
            .certificate
            .context("ACME order did not return a certificate URL")?;

        // 10. Download certificate chain.
        let cert_jws = sign_jws_kid(&account_key, &account_url, &cert_url, &nonce, None)?;
        let cert_resp = client
            .post(&cert_url)
            .header("Content-Type", "application/jose+json")
            .header("Accept", "application/pem-certificate-chain")
            .body(cert_jws)
            .send()
            .await
            .context("downloading ACME certificate chain")?;
        if !cert_resp.status().is_success() {
            let status = cert_resp.status();
            let body = cert_resp.text().await.unwrap_or_default();
            bail!("ACME certificate download failed ({status}): {body}");
        }
        let fullchain_pem = cert_resp
            .bytes()
            .await
            .context("reading ACME certificate chain bytes")?;

        // 11. Persist fullchain + privkey and hot-reload TLS identity.
        let cert_dir = self.cert_dir();
        std::fs::create_dir_all(&cert_dir)
            .with_context(|| format!("creating {}", cert_dir.display()))?;
        std::fs::write(self.fullchain_path(), &fullchain_pem)
            .context("writing fullchain.pem")?;
        write_private_file(&self.privkey_path(), &cert_key_pem)?;

        let cert = X509::from_pem(&fullchain_pem).context("parsing issued certificate PEM")?;
        let expires_at = x509_not_after_unix(&cert);
        let id = native_tls::Identity::from_pkcs8(&fullchain_pem, &cert_key_pem)
            .context("building TLS identity from issued certificate")?;
        self.identity.store(Arc::new(Some(id)));
        self.set_status(AcmeCertStatus {
            state: AcmeCertState::Active,
            ip_address: Some(ip.to_string()),
            expires_at,
            last_error: None,
        });
        info!(%ip, ?expires_at, "acme_ip_cert: issued and activated Let's Encrypt short-lived IP certificate");
        Ok(())
    }
}

#[derive(Deserialize)]
struct AcmeDirectory {
    #[serde(rename = "newNonce")]
    new_nonce: String,
    #[serde(rename = "newAccount")]
    new_account: String,
    #[serde(rename = "newOrder")]
    new_order: String,
}

#[derive(Deserialize)]
struct AcmeOrder {
    status: String,
    authorizations: Vec<String>,
    finalize: String,
    #[serde(default)]
    certificate: Option<String>,
}

#[derive(Deserialize)]
struct AcmeAuthorization {
    status: String,
    challenges: Vec<AcmeChallenge>,
}

#[derive(Deserialize)]
struct AcmeChallenge {
    #[serde(rename = "type")]
    challenge_type: String,
    url: String,
    token: String,
}

fn clear_tokens(challenges: &DashMap<String, String>, tokens: &[String]) {
    for t in tokens {
        challenges.remove(t);
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn bytes_to_ip(bytes: &[u8]) -> Option<IpAddr> {
    if bytes.len() == 4 {
        let arr: [u8; 4] = bytes.try_into().ok()?;
        Some(IpAddr::from(arr))
    } else if bytes.len() == 16 {
        let arr: [u8; 16] = bytes.try_into().ok()?;
        Some(IpAddr::from(arr))
    } else {
        None
    }
}

fn x509_not_after_unix(cert: &X509) -> Option<u64> {
    let epoch = openssl::asn1::Asn1Time::from_unix(0).ok()?;
    let diff = epoch.diff(cert.not_after()).ok()?;
    let secs = (diff.days as i64) * 86_400 + (diff.secs as i64);
    u64::try_from(secs).ok()
}

fn write_private_file(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(path, data).with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn generate_ec_p256() -> Result<PKey<Private>> {
    let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).context("EC P-256 group")?;
    let ec_key = EcKey::generate(&group).context("generating EC P-256 key")?;
    PKey::from_ec_key(ec_key).context("wrapping EC key in PKey")
}

fn load_or_create_account_key(path: &Path) -> Result<PKey<Private>> {
    if path.exists() {
        let pem = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        return PKey::private_key_from_pem(&pem).context("parsing ACME account key PEM");
    }
    let key = generate_ec_p256()?;
    let pem = key.private_key_to_pem_pkcs8().context("encoding account key PEM")?;
    write_private_file(path, &pem)?;
    Ok(key)
}

fn ec_jwk_json(key: &PKey<Private>) -> Result<serde_json::Value> {
    let ec = key.ec_key().context("reading EC key")?;
    let group = ec.group();
    let mut ctx = openssl::bn::BigNumContext::new().context("BigNumContext")?;
    let mut x = openssl::bn::BigNum::new().context("BigNum x")?;
    let mut y = openssl::bn::BigNum::new().context("BigNum y")?;
    ec.public_key()
        .affine_coordinates_gfp(group, &mut x, &mut y, &mut ctx)
        .context("extracting EC public key coordinates")?;
    let x_bytes = x.to_vec_padded(32).context("padding x coordinate")?;
    let y_bytes = y.to_vec_padded(32).context("padding y coordinate")?;
    // Keys MUST be in lexicographical order for RFC 7638 thumbprint.
    Ok(serde_json::json!({
        "crv": "P-256",
        "kty": "EC",
        "x": URL_SAFE_NO_PAD.encode(x_bytes),
        "y": URL_SAFE_NO_PAD.encode(y_bytes),
    }))
}

fn compute_jwk_thumbprint(jwk: &serde_json::Value) -> Result<String> {
    let canonical = format!(
        r#"{{"crv":"{}","kty":"{}","x":"{}","y":"{}"}}"#,
        jwk["crv"].as_str().context("jwk.crv")?,
        jwk["kty"].as_str().context("jwk.kty")?,
        jwk["x"].as_str().context("jwk.x")?,
        jwk["y"].as_str().context("jwk.y")?,
    );
    let digest = Sha256::digest(canonical.as_bytes());
    Ok(URL_SAFE_NO_PAD.encode(digest))
}

fn sign_es256(key: &PKey<Private>, input: &[u8]) -> Result<String> {
    let mut signer = Signer::new(MessageDigest::sha256(), key).context("creating ES256 signer")?;
    signer.update(input).context("feeding ES256 input")?;
    let der = signer.sign_to_vec().context("signing ES256")?;
    let sig = EcdsaSig::from_der(&der).context("decoding ECDSA DER signature")?;
    let r = sig.r().to_vec_padded(32).context("padding ECDSA r")?;
    let s = sig.s().to_vec_padded(32).context("padding ECDSA s")?;
    let mut raw = Vec::with_capacity(64);
    raw.extend_from_slice(&r);
    raw.extend_from_slice(&s);
    Ok(URL_SAFE_NO_PAD.encode(raw))
}

fn sign_jws_inner(
    key: &PKey<Private>,
    protected: &serde_json::Value,
    payload: Option<&serde_json::Value>,
) -> Result<String> {
    let protected_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(protected)?);
    let payload_b64 = match payload {
        Some(p) => URL_SAFE_NO_PAD.encode(serde_json::to_vec(p)?),
        None => String::new(),
    };
    let signing_input = format!("{protected_b64}.{payload_b64}");
    let sig_b64 = sign_es256(key, signing_input.as_bytes())?;
    Ok(serde_json::to_string(&serde_json::json!({
        "protected": protected_b64,
        "payload": payload_b64,
        "signature": sig_b64,
    }))?)
}

fn sign_jws_jwk(
    key: &PKey<Private>,
    jwk: &serde_json::Value,
    url: &str,
    nonce: &str,
    payload: Option<&serde_json::Value>,
) -> Result<String> {
    let protected = serde_json::json!({
        "alg": "ES256",
        "jwk": jwk,
        "nonce": nonce,
        "url": url,
    });
    sign_jws_inner(key, &protected, payload)
}

fn sign_jws_kid(
    key: &PKey<Private>,
    kid: &str,
    url: &str,
    nonce: &str,
    payload: Option<&serde_json::Value>,
) -> Result<String> {
    let protected = serde_json::json!({
        "alg": "ES256",
        "kid": kid,
        "nonce": nonce,
        "url": url,
    });
    sign_jws_inner(key, &protected, payload)
}

async fn fetch_nonce(client: &reqwest::Client, new_nonce_url: &str) -> Result<String> {
    let resp = client
        .head(new_nonce_url)
        .send()
        .await
        .context("fetching ACME replay nonce")?;
    resp.headers()
        .get("replay-nonce")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .context("missing Replay-Nonce header")
}

async fn take_nonce(
    resp: &reqwest::Response,
    client: &reqwest::Client,
    new_nonce_url: &str,
) -> Result<String> {
    if let Some(n) = resp.headers().get("replay-nonce").and_then(|v| v.to_str().ok()) {
        return Ok(n.to_owned());
    }
    fetch_nonce(client, new_nonce_url).await
}

fn generate_ip_cert_key_and_csr(ip: IpAddr) -> Result<(Vec<u8>, Vec<u8>)> {
    let key = generate_ec_p256()?;
    let key_pem = key
        .private_key_to_pem_pkcs8()
        .context("encoding certificate private key PEM")?;

    let mut req_builder = X509ReqBuilder::new().context("creating X509ReqBuilder")?;
    req_builder.set_pubkey(&key).context("setting CSR pubkey")?;
    // Empty subject name is recommended for IP-only certificates.
    let name = X509NameBuilder::new().context("creating X509NameBuilder")?.build();
    req_builder.set_subject_name(&name).context("setting empty CSR subject")?;

    let san = SubjectAlternativeName::new()
        .ip(&ip.to_string())
        .build(&req_builder.x509v3_context(None))
        .context("building IP SubjectAlternativeName extension")?;
    let mut exts = openssl::stack::Stack::new().context("creating X509 extension stack")?;
    exts.push(san).context("pushing IP SAN extension")?;
    req_builder.add_extensions(&exts).context("adding CSR extensions")?;
    req_builder
        .sign(&key, MessageDigest::sha256())
        .context("signing CSR")?;
    let csr_der = req_builder.build().to_der().context("encoding CSR as DER")?;
    Ok((key_pem, csr_der))
}

struct Port80Guard {
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for Port80Guard {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_http01_listener(challenges: Arc<DashMap<String, String>>) -> Option<Port80Guard> {
    let listener = match tokio::net::TcpListener::bind("[::]:80").await {
        Ok(l) => l,
        Err(_) => match tokio::net::TcpListener::bind("0.0.0.0:80").await {
            Ok(l) => l,
            Err(err) => {
                warn!("acme_ip_cert: could not bind port 80 for http-01 challenge ({err}); relying on main API listener or reverse proxy");
                return None;
            }
        },
    };
    info!("acme_ip_cert: listening on port 80 for ACME http-01 challenge");
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let challenges = challenges.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("");
                let prefix = "/.well-known/acme-challenge/";
                if let Some(token) = path.strip_prefix(prefix)
                    && let Some(val) = challenges.get(token)
                {
                    let body = val.value();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }
                let _ = stream
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            });
        }
    });
    Some(Port80Guard { handle })
}
