use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use aws_lc_rs::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use sqlx::SqlitePool;
use web_push::{SubscriptionInfo, VapidSignature, VapidSignatureBuilder};

pub(super) const MANAGED_KEY_FILE: &str = "web-push-vapid.pem";

pub(super) struct PushConfig {
    pub pem: Vec<u8>,
    pub public_key: String,
    pub subject: String,
    data_dir: PathBuf,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct AppleSignature {
    issued_at_ms: u64,
    token: String,
}

impl PushConfig {
    pub(super) fn sign(&self, subscription: &SubscriptionInfo) -> anyhow::Result<VapidSignature> {
        if url::Url::parse(&subscription.endpoint)?.host_str() == Some("web.push.apple.com") {
            return self.apple_signature_at(
                subscription,
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)?
                    .as_millis()
                    .try_into()?,
            );
        }
        self.new_signature(subscription)
    }

    fn new_signature(&self, subscription: &SubscriptionInfo) -> anyhow::Result<VapidSignature> {
        let mut signature = VapidSignatureBuilder::from_pem(self.pem.as_slice(), subscription)?;
        signature.add_claim("sub", self.subject.clone());
        Ok(signature.build()?)
    }

    fn apple_signature_path(&self) -> PathBuf {
        self.data_dir
            .join(format!("web-push-apple-{}.jwt", self.public_key))
    }

    // The delivery gate serializes this read and replacement across processes.
    // Apple's JWT audience covers all subscriptions on this origin. Retain the
    // token across startup and reuse it for at least one hour for the same key.
    fn apple_signature_at(
        &self,
        subscription: &SubscriptionInfo,
        now_ms: u64,
    ) -> anyhow::Result<VapidSignature> {
        const ROTATION_MS: u64 = 3600 * 1000;
        let path = self.apple_signature_path();
        match read_private_file(open_private_file(&path, true)) {
            Ok(bytes) => {
                let cached: AppleSignature = serde_json::from_slice(&bytes)?;
                if now_ms.saturating_sub(cached.issued_at_ms) < ROTATION_MS {
                    return Ok(VapidSignature {
                        auth_t: cached.token,
                        auth_k: URL_SAFE_NO_PAD.decode(&self.public_key)?,
                    });
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }

        let signature = self.new_signature(subscription)?;
        let mut file = private_tempfile(&self.data_dir)?;
        serde_json::to_writer(
            file.as_file_mut(),
            &AppleSignature {
                issued_at_ms: now_ms,
                token: signature.auth_t.clone(),
            },
        )?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        sync_directory(&self.data_dir)?;
        Ok(signature)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ConfigError {
    SubjectRequired,
    InvalidSubject,
    ExplicitKeyUnavailable,
    ManagedKeyUnavailable,
}

pub(super) async fn load(
    pool: &SqlitePool,
    data_dir: &Path,
    ui_origin: Option<&str>,
    explicit_key: Option<&OsStr>,
    explicit_subject: Option<&OsStr>,
) -> Result<PushConfig, ConfigError> {
    let subject = match explicit_subject {
        Some(value) => value
            .to_str()
            .filter(|value| valid_subject(value))
            .ok_or(ConfigError::InvalidSubject)?,
        None => ui_origin
            .filter(|origin| server_access::validate_public_url(origin).is_ok())
            .ok_or(ConfigError::SubjectRequired)?,
    };
    let pem = match explicit_key {
        Some(path) => read_private_file(open_private_file(Path::new(path), false))
            .map_err(|_| ConfigError::ExplicitKeyUnavailable)?,
        None => {
            return managed(pool, data_dir, subject)
                .await
                .map_err(|_| ConfigError::ManagedKeyUnavailable);
        }
    };
    parse_config(pem, subject, data_dir).map_err(|_| ConfigError::ExplicitKeyUnavailable)
}

fn valid_subject(value: &str) -> bool {
    if value.trim() != value || value.chars().any(char::is_whitespace) {
        return false;
    }
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    match url.scheme() {
        "https" => {
            value.starts_with("https://")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        }
        "mailto" => {
            url.cannot_be_a_base()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path().split_once('@').is_some_and(|(local, domain)| {
                    !local.is_empty() && !domain.is_empty() && !domain.contains('@')
                })
        }
        _ => false,
    }
}

fn parse_config(pem: Vec<u8>, subject: &str, data_dir: &Path) -> anyhow::Result<PushConfig> {
    let key = VapidSignatureBuilder::from_pem_no_sub(pem.as_slice())?;
    let public_key = URL_SAFE_NO_PAD.encode(key.get_public_key());
    Ok(PushConfig {
        pem,
        data_dir: data_dir.to_owned(),
        public_key,
        subject: subject.into(),
    })
}

async fn managed(pool: &SqlitePool, data_dir: &Path, subject: &str) -> anyhow::Result<PushConfig> {
    // Serialise initialisation with other servers using the same instance DB.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let expected: Option<String> =
        sqlx::query_scalar("SELECT public_key FROM web_push_managed_key WHERE singleton=1")
            .fetch_optional(&mut *tx)
            .await?;
    if expected.is_none() {
        let has_subscriptions: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM web_push_subscriptions)")
                .fetch_one(&mut *tx)
                .await?;
        anyhow::ensure!(
            !has_subscriptions,
            "Existing subscriptions without a managed key identity"
        );
    }
    let path = data_dir.join(MANAGED_KEY_FILE);
    let pem = match open_private_file(&path, true) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && expected.is_none() => {
            create_managed(data_dir, &path)?;
            read_private_file(open_private_file(&path, true))?
        }
        file => read_private_file(file)?,
    };
    let config = parse_config(pem, subject, data_dir)?;
    if let Some(expected) = expected {
        anyhow::ensure!(
            config.public_key == expected,
            "Managed Web Push key changed"
        );
    } else {
        sqlx::query("INSERT INTO web_push_managed_key(singleton,public_key) VALUES(1,?)")
            .bind(&config.public_key)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(config)
}

fn read_private_file(file: io::Result<File>) -> io::Result<Vec<u8>> {
    const MAX_FILE_BYTES: u64 = 64 * 1024;
    let file = file?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn open_private_file(path: &Path, require_private: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let no_follow = if require_private { libc::O_NOFOLLOW } else { 0 };
        options.custom_flags(libc::O_NONBLOCK | no_follow);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if require_private && file.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    #[cfg(not(unix))]
    let _ = require_private;
    Ok(file)
}

fn private_tempfile(data_dir: &Path) -> io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".web-push-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o600));
    }
    builder.tempfile_in(data_dir)
}

fn sync_directory(data_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(data_dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = data_dir;
    Ok(())
}

fn create_managed(data_dir: &Path, path: &Path) -> anyhow::Result<()> {
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .map_err(|_| anyhow::anyhow!("Web Push key generation failed"))?;
    let mut file = private_tempfile(data_dir)?;
    writeln!(file, "-----BEGIN PRIVATE KEY-----")?;
    for line in STANDARD.encode(key.as_ref()).as_bytes().chunks(64) {
        file.write_all(line)?;
        file.write_all(b"\n")?;
    }
    writeln!(file, "-----END PRIVATE KEY-----")?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(path) {
        Ok(_) => {}
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.error.into()),
    }
    sync_directory(data_dir)?;
    Ok(())
}

#[cfg(test)]
pub(super) fn test_config(data_dir: &Path) -> PushConfig {
    let path = data_dir.join(MANAGED_KEY_FILE);
    create_managed(data_dir, &path).unwrap();
    parse_config(
        read_private_file(open_private_file(&path, true)).unwrap(),
        "https://lvk.example.org",
        data_dir,
    )
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://lvk.example.org";

    async fn database(path: &Path) -> SqlitePool {
        let url = format!("sqlite://{}?mode=rwc", path.display());
        SqlitePool::connect(&url).await.unwrap()
    }

    async fn fixture(pool: &SqlitePool) {
        sqlx::raw_sql("CREATE TABLE web_push_subscriptions (id INTEGER PRIMARY KEY);
                       CREATE TABLE web_push_managed_key (singleton INTEGER PRIMARY KEY, public_key TEXT NOT NULL);")
            .execute(pool).await.unwrap();
    }

    #[tokio::test]
    async fn apple_signature_child() {
        let Some(directory) = std::env::var_os("LVK_TEST_APPLE_SIGNATURE_DIR") else {
            return;
        };
        let directory = Path::new(&directory);
        let path = directory.join(MANAGED_KEY_FILE);
        let config = parse_config(
            read_private_file(open_private_file(&path, true)).unwrap(),
            ORIGIN,
            directory,
        )
        .unwrap();
        let gate = super::super::gate::DeliveryGate::new(directory);
        let _guard = gate.lock().await.unwrap();
        let (endpoint, now) = std::env::var("LVK_TEST_APPLE_SIGNATURE_ENDPOINT_TIME")
            .unwrap()
            .split_once(':')
            .map(|(endpoint, now)| (endpoint.to_owned(), now.parse().unwrap()))
            .unwrap();
        let subscription = SubscriptionInfo::new(
            format!("https://web.push.apple.com/{endpoint}"),
            String::new(),
            String::new(),
        );
        config.apple_signature_at(&subscription, now).unwrap();
    }

    #[test]
    fn apple_signature_survives_concurrent_processes_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let start = |endpoint_time| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "routes::web_push::vapid::tests::apple_signature_child",
                    "--quiet",
                ])
                .env("LVK_TEST_APPLE_SIGNATURE_DIR", dir.path())
                .env("LVK_TEST_APPLE_SIGNATURE_ENDPOINT_TIME", endpoint_time)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut first = start("first:10000000");
        let mut second = start("second:10000000");
        assert!(first.wait().unwrap().success());
        assert!(second.wait().unwrap().success());
        let read = || {
            serde_json::from_slice::<AppleSignature>(
                &std::fs::read(config.apple_signature_path()).unwrap(),
            )
            .unwrap()
        };
        let original = read();
        assert_eq!(original.issued_at_ms, 10_000_000);
        assert!(start("restarted:13599999").wait().unwrap().success());
        let reused = read();
        assert_eq!(reused.issued_at_ms, 10_000_000);
        assert!(reused.token == original.token);
        assert!(start("rotated:13600000").wait().unwrap().success());
        assert_eq!(read().issued_at_ms, 13_600_000);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(config.apple_signature_path())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[tokio::test]
    async fn managed_key_survives_restart_and_concurrent_initialisation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("push.sqlite");
        let a = database(&path).await;
        fixture(&a).await;
        let b = database(&path).await;
        let (first, second) = tokio::join!(
            load(&a, dir.path(), Some(ORIGIN), None, None),
            load(&b, dir.path(), Some(ORIGIN), None, None),
        );
        let first = first.unwrap();
        assert_eq!(first.public_key, second.unwrap().public_key);
        assert_eq!(first.subject, ORIGIN);
        a.close().await;
        b.close().await;
        let c = database(&path).await;
        let after = load(&c, dir.path(), Some(ORIGIN), None, None)
            .await
            .unwrap();
        assert_eq!(after.public_key, first.public_key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dir.path().join(MANAGED_KEY_FILE))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[tokio::test]
    async fn unavailable_subject_and_explicit_settings_never_create_a_fallback_key() {
        let dir = tempfile::tempdir().unwrap();
        let pool = database(&dir.path().join("push.sqlite")).await;
        fixture(&pool).await;
        let path = dir.path().join(MANAGED_KEY_FILE);
        for origin in [
            None,
            Some("http://lvk.example.org"),
            Some("https://lvk.example.org/not-an-origin"),
        ] {
            let result = load(&pool, dir.path(), origin, None, None).await;
            assert_eq!(result.err(), Some(ConfigError::SubjectRequired));
        }
        for subject in [
            "",
            "http://example.org",
            "mailto:",
            "mailto:bad",
            "https://user@example.org",
        ] {
            let result = load(
                &pool,
                dir.path(),
                Some(ORIGIN),
                None,
                Some(OsStr::new(subject)),
            )
            .await;
            assert_eq!(result.err(), Some(ConfigError::InvalidSubject));
        }
        let explicit = dir.path().join("explicit.pem");
        let result = load(
            &pool,
            dir.path(),
            Some(ORIGIN),
            Some(explicit.as_os_str()),
            None,
        )
        .await;
        assert_eq!(result.err(), Some(ConfigError::ExplicitKeyUnavailable));
        std::fs::write(&explicit, b"invalid pem").unwrap();
        let result = load(
            &pool,
            dir.path(),
            Some(ORIGIN),
            Some(explicit.as_os_str()),
            None,
        )
        .await;
        assert_eq!(result.err(), Some(ConfigError::ExplicitKeyUnavailable));
        assert!(!path.exists());
        std::fs::remove_file(&explicit).unwrap();
        create_managed(dir.path(), &explicit).unwrap();
        let result = load(
            &pool,
            dir.path(),
            Some(ORIGIN),
            Some(explicit.as_os_str()),
            Some(OsStr::new("mailto:admin@example.org")),
        )
        .await
        .unwrap();
        assert_eq!(result.subject, "mailto:admin@example.org");
        assert!(!path.exists());
        let managed = load(&pool, dir.path(), Some(ORIGIN), None, None)
            .await
            .unwrap();
        let manual = load(
            &pool,
            dir.path(),
            Some(ORIGIN),
            Some(explicit.as_os_str()),
            None,
        )
        .await
        .unwrap();
        assert_ne!(managed.public_key, manual.public_key);
        assert_eq!(manual.public_key, result.public_key);
        assert_eq!(manual.subject, ORIGIN);
    }

    #[tokio::test]
    async fn lost_corrupt_or_replaced_managed_keys_are_never_regenerated() {
        let dir = tempfile::tempdir().unwrap();
        let pool = database(&dir.path().join("push.sqlite")).await;
        fixture(&pool).await;
        let path = dir.path().join(MANAGED_KEY_FILE);
        sqlx::query("INSERT INTO web_push_subscriptions VALUES(1)")
            .execute(&pool)
            .await
            .unwrap();
        let result = load(&pool, dir.path(), Some(ORIGIN), None, None).await;
        assert_eq!(result.err(), Some(ConfigError::ManagedKeyUnavailable));
        assert!(!path.exists());
        sqlx::query("DELETE FROM web_push_subscriptions")
            .execute(&pool)
            .await
            .unwrap();

        let original = load(&pool, dir.path(), Some(ORIGIN), None, None)
            .await
            .unwrap();
        std::fs::write(&path, b"corrupt").unwrap();
        let result = load(&pool, dir.path(), Some(ORIGIN), None, None).await;
        assert_eq!(result.err(), Some(ConfigError::ManagedKeyUnavailable));
        assert_eq!(std::fs::read(&path).unwrap(), b"corrupt");
        std::fs::remove_file(&path).unwrap();
        let result = load(&pool, dir.path(), Some(ORIGIN), None, None).await;
        assert_eq!(result.err(), Some(ConfigError::ManagedKeyUnavailable));
        assert!(!path.exists());
        create_managed(dir.path(), &path).unwrap();
        let result = load(&pool, dir.path(), Some(ORIGIN), None, None).await;
        assert_eq!(result.err(), Some(ConfigError::ManagedKeyUnavailable));
        std::fs::write(&path, original.pem).unwrap();
        let restored = load(&pool, dir.path(), Some(ORIGIN), None, None)
            .await
            .unwrap();
        assert_eq!(restored.public_key, original.public_key);
    }
}
