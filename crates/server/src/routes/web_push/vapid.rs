use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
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
    pub apple_signature: Mutex<Option<(Instant, VapidSignature)>>,
}

impl PushConfig {
    pub(super) fn sign(&self, subscription: &SubscriptionInfo) -> anyhow::Result<VapidSignature> {
        if url::Url::parse(&subscription.endpoint)?.host_str() == Some("web.push.apple.com") {
            return self.apple_signature_at(subscription, Instant::now());
        }
        self.new_signature(subscription)
    }

    fn new_signature(&self, subscription: &SubscriptionInfo) -> anyhow::Result<VapidSignature> {
        let mut signature = VapidSignatureBuilder::from_pem(self.pem.as_slice(), subscription)?;
        signature.add_claim("sub", self.subject.clone());
        Ok(signature.build()?)
    }

    fn apple_signature_at(
        &self,
        subscription: &SubscriptionInfo,
        now: Instant,
    ) -> anyhow::Result<VapidSignature> {
        const APPLE_ROTATION: Duration = Duration::from_secs(3600);
        // The JWT's audience is the Apple origin, so reuse it across devices.
        // Apple's Web Push service asks providers to refresh at most hourly.
        let mut cached = self
            .apple_signature
            .lock()
            .map_err(|_| anyhow::anyhow!("Apple Web Push signing cache unavailable"))?;
        if let Some((created, signature)) = &*cached
            && now.saturating_duration_since(*created) < APPLE_ROTATION
        {
            return Ok(signature.clone());
        }
        let signature = self.new_signature(subscription)?;
        *cached = Some((now, signature.clone()));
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
        Some(path) => read_key(open_key(Path::new(path), false))
            .map_err(|_| ConfigError::ExplicitKeyUnavailable)?,
        None => {
            return managed(pool, data_dir, subject)
                .await
                .map_err(|_| ConfigError::ManagedKeyUnavailable);
        }
    };
    parse_config(pem, subject).map_err(|_| ConfigError::ExplicitKeyUnavailable)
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

fn parse_config(pem: Vec<u8>, subject: &str) -> anyhow::Result<PushConfig> {
    let key = VapidSignatureBuilder::from_pem_no_sub(pem.as_slice())?;
    Ok(PushConfig {
        pem,
        public_key: URL_SAFE_NO_PAD.encode(key.get_public_key()),
        subject: subject.into(),
        apple_signature: Mutex::default(),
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
    let pem = match open_key(&path, true) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && expected.is_none() => {
            create_managed(data_dir, &path)?;
            read_key(open_key(&path, true))?
        }
        file => read_key(file)?,
    };
    let config = parse_config(pem, subject)?;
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

fn read_key(file: io::Result<File>) -> io::Result<Vec<u8>> {
    const MAX_KEY_BYTES: u64 = 64 * 1024;
    let file = file?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_KEY_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_KEY_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_KEY_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn open_key(path: &Path, managed: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let no_follow = if managed { libc::O_NOFOLLOW } else { 0 };
        options.custom_flags(libc::O_NONBLOCK | no_follow);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if managed && file.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    #[cfg(not(unix))]
    let _ = managed;
    Ok(file)
}

fn create_managed(data_dir: &Path, path: &Path) -> anyhow::Result<()> {
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .map_err(|_| anyhow::anyhow!("Web Push key generation failed"))?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".web-push-vapid-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o600));
    }
    let mut file = builder.tempfile_in(data_dir)?;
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
    #[cfg(unix)]
    File::open(data_dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
pub(super) fn test_config(data_dir: &Path) -> PushConfig {
    let path = data_dir.join(MANAGED_KEY_FILE);
    create_managed(data_dir, &path).unwrap();
    parse_config(
        read_key(open_key(&path, true)).unwrap(),
        "https://lvk.example.org",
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

    #[test]
    fn apple_uses_the_same_vapid_signature_across_endpoints_until_an_hour() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let first = SubscriptionInfo::new("https://web.push.apple.com/first", "", "");
        let second = SubscriptionInfo::new("https://web.push.apple.com/second", "", "");
        let now = Instant::now();
        let original = config.apple_signature_at(&first, now).unwrap();
        let reused = config
            .apple_signature_at(&second, now + Duration::from_secs(3599))
            .unwrap();
        assert_eq!(original, reused);
        let later = now + Duration::from_secs(3600);
        config.apple_signature_at(&second, later).unwrap();
        assert_eq!(
            config.apple_signature.lock().unwrap().as_ref().unwrap().0,
            later
        );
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
