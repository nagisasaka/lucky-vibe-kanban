use std::{
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqlitePool};
use uuid::Uuid;

use super::file::{FileError, read_regular};

pub const MAX_PET_IMAGE_BYTES: usize = 20 * 1024 * 1024;

pub struct PetImages<'a> {
    pool: &'a SqlitePool,
    directory: PathBuf,
}

#[derive(FromRow)]
struct PetImage {
    id: Uuid,
    size_bytes: Option<i64>,
    hash: String,
    legacy_file_path: Option<String>,
}

impl PetImages<'_> {
    pub fn for_instance(pool: &SqlitePool) -> PetImages<'_> {
        PetImages {
            pool,
            directory: utils::assets::asset_dir().join("pets"),
        }
    }

    pub async fn store(&self, bytes: &[u8]) -> Result<Uuid, FileError> {
        if bytes.len() > MAX_PET_IMAGE_BYTES {
            return Err(FileError::TooLarge(
                bytes.len() as u64,
                MAX_PET_IMAGE_BYTES as u64,
            ));
        }
        let id = Uuid::new_v4();
        let mime_type = pet_image_mime_type(bytes).ok_or(FileError::Placement)?;
        let hash = hash_bytes(bytes);
        self.ensure_directory()?;
        let destination = self.directory.join(id.to_string());
        install_image(&destination, bytes)?;

        if let Err(error) =
            sqlx::query("INSERT INTO pet_images(id,mime_type,size_bytes,hash) VALUES(?,?,?,?)")
                .bind(id)
                .bind(mime_type)
                .bind(bytes.len() as i64)
                .bind(hash)
                .execute(self.pool)
                .await
        {
            if let Err(cleanup) = fs::remove_file(&destination) {
                tracing::warn!(%id, %cleanup, "Could not roll back Pet image write");
            }
            return Err(error.into());
        }
        Ok(id)
    }

    pub async fn load(&self, id: Uuid) -> Result<(Vec<u8>, &'static str), FileError> {
        let image = sqlx::query_as::<_, PetImage>(
            "SELECT id,size_bytes,hash,legacy_file_path FROM pet_images
             WHERE id=? AND legacy_file_path IS NULL",
        )
        .bind(id)
        .fetch_optional(self.pool)
        .await?
        .ok_or(FileError::NotFound)?;
        let bytes = self.read_instance_image(&image)?;
        let mime_type = pet_image_mime_type(&bytes).ok_or(FileError::Placement)?;
        Ok((bytes, mime_type))
    }

    pub async fn migrate_legacy(&self) -> Result<(), FileError> {
        self.migrate_from(&utils::cache_dir()).await
    }

    async fn migrate_from(&self, old_cache: &Path) -> Result<(), FileError> {
        let pending = sqlx::query_as::<_, PetImage>(
            "SELECT id,size_bytes,hash,legacy_file_path FROM pet_images WHERE legacy_file_path IS NOT NULL",
        )
        .fetch_all(self.pool)
        .await?;
        for image in pending {
            let bytes = match self.copy_legacy_image(&image, old_cache) {
                Ok(bytes) => bytes,
                Err(error) => {
                    tracing::warn!(pet_image_id = %image.id, %error, "Pet image migration will be retried on next startup");
                    continue;
                }
            };
            let Some(mime_type) = pet_image_mime_type(&bytes) else {
                tracing::warn!(pet_image_id = %image.id, "Legacy Pet image is neither PNG nor WebP");
                continue;
            };
            sqlx::query(
                "UPDATE pet_images SET legacy_file_path=NULL, mime_type=?, size_bytes=? WHERE id=?",
            )
            .bind(mime_type)
            .bind(bytes.len() as i64)
            .bind(image.id)
            .execute(self.pool)
            .await?;
        }
        Ok(())
    }

    fn ensure_directory(&self) -> Result<(), FileError> {
        match fs::create_dir(&self.directory) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                check_directory(&self.directory)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn read_instance_image(&self, image: &PetImage) -> Result<Vec<u8>, FileError> {
        check_directory(&self.directory)?;
        read_verified(image, &self.directory.join(image.id.to_string()))
    }

    fn copy_legacy_image(&self, image: &PetImage, old_cache: &Path) -> Result<Vec<u8>, FileError> {
        match self.read_instance_image(image) {
            Ok(bytes) => return Ok(bytes),
            Err(FileError::NotFound) => {}
            Err(error) => return Err(error),
        }
        let name = image
            .legacy_file_path
            .as_deref()
            .filter(|name| {
                let mut components = Path::new(name).components();
                name.find(['/', '\\']).is_none()
                    && matches!(components.next(), Some(Component::Normal(_)))
                    && components.next().is_none()
            })
            .ok_or(FileError::Placement)?;
        // The previous store used attachments first with an images fallback.
        let primary = read_legacy(image, &old_cache.join("attachments"), name);
        let bytes = match primary {
            Err(FileError::NotFound) => read_legacy(image, &old_cache.join("images"), name)?,
            result => result?,
        };
        if pet_image_mime_type(&bytes).is_none() {
            return Err(FileError::Placement);
        }
        self.ensure_directory()?;
        let destination = self.directory.join(image.id.to_string());
        match install_image(&destination, &bytes) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // A concurrent startup may have installed the same image.
            }
            Err(error) => return Err(error.into()),
        }
        self.read_instance_image(image)
    }
}

pub fn pet_image_mime_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

fn hash_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn check_directory(path: &Path) -> Result<(), FileError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(FileError::Placement),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(FileError::NotFound),
        Err(error) => Err(error.into()),
    }
}

fn read_legacy(image: &PetImage, directory: &Path, name: &str) -> Result<Vec<u8>, FileError> {
    check_directory(directory)?;
    read_verified(image, &directory.join(name))
}

fn read_verified(image: &PetImage, path: &Path) -> Result<Vec<u8>, FileError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(FileError::Placement),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(FileError::NotFound),
        Err(error) => return Err(error.into()),
    }
    let bytes = read_regular(path)?;
    if image
        .size_bytes
        .is_some_and(|size| size != bytes.len() as i64)
        || image.hash != hash_bytes(&bytes)
    {
        return Err(FileError::Placement);
    }
    Ok(bytes)
}

fn install_image(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut staged = tempfile::NamedTempFile::new_in(
        destination
            .parent()
            .expect("Pet image destination has a parent"),
    )?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(destination).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The storage layer recognizes image signatures and validates byte identity.
    // Pet package and atlas validation is covered by the frontend tests.
    const SPRITE_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nfixture spritesheet";
    const MIGRATION: &str = include_str!("../../../db/migrations/20261201140000_pet_images.sql");

    async fn legacy_database() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE attachments(id BLOB PRIMARY KEY,mime_type TEXT,size_bytes INTEGER,hash TEXT,file_path TEXT);
             CREATE TABLE scratch(scratch_type TEXT,payload TEXT);",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[tokio::test]
    async fn migrates_referenced_pet_images_only_and_reuses_verified_copy_after_restart() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("common-cache");
        let old_attachments = cache.join("attachments");
        let old_images = cache.join("images");
        fs::create_dir_all(&old_attachments).unwrap();
        fs::create_dir(&old_images).unwrap();
        let fallback_copy = old_images.join("sprite.png");
        fs::write(&fallback_copy, SPRITE_BYTES).unwrap();
        let other_copy = old_attachments.join("other.txt");
        fs::write(&other_copy, b"other instance may still use this").unwrap();
        let assets = root.path().join("instance-data");
        fs::create_dir(&assets).unwrap();

        let pool = legacy_database().await;
        let pet_id = Uuid::new_v4();
        let unreferenced_id = Uuid::new_v4();
        for (id, name) in [(pet_id, "sprite.png"), (unreferenced_id, "other.txt")] {
            sqlx::query("INSERT INTO attachments VALUES(?,'image/png',?,?,?)")
                .bind(id)
                .bind(SPRITE_BYTES.len() as i64)
                .bind(hash_bytes(SPRITE_BYTES))
                .bind(name)
                .execute(&pool)
                .await
                .unwrap();
        }
        let preferences = serde_json::json!({
            "type": "UI_PREFERENCES",
            "data": {"pet_preferences": {"pets": ["bad entry", {"attachmentId": pet_id}]}}
        });
        sqlx::query(
            "INSERT INTO scratch VALUES('UI_PREFERENCES','invalid-json'),('UI_PREFERENCES',?)",
        )
        .bind(preferences.to_string())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(MIGRATION).execute(&pool).await.unwrap();
        let service = PetImages {
            pool: &pool,
            directory: assets.join("pets"),
        };
        fs::write(old_attachments.join("sprite.png"), b"corruption").unwrap();
        service.migrate_from(&cache).await.unwrap();
        assert!(matches!(
            service.load(pet_id).await,
            Err(FileError::NotFound)
        ));
        assert!(!service.directory.exists());

        fs::remove_file(old_attachments.join("sprite.png")).unwrap();
        service.migrate_from(&cache).await.unwrap();
        assert_eq!(
            service.load(pet_id).await.unwrap(),
            (SPRITE_BYTES.to_vec(), "image/png")
        );
        assert!(matches!(
            service.load(unreferenced_id).await,
            Err(FileError::NotFound)
        ));
        assert_eq!(fs::read(&fallback_copy).unwrap(), SPRITE_BYTES);
        assert_eq!(
            fs::read(&other_copy).unwrap(),
            b"other instance may still use this"
        );

        // Recover the interruption between atomic copy and reference switch.
        sqlx::query("UPDATE pet_images SET legacy_file_path='sprite.png' WHERE id=?")
            .bind(pet_id)
            .execute(&pool)
            .await
            .unwrap();
        let reopened = PetImages {
            pool: &pool,
            directory: assets.join("pets"),
        };
        reopened
            .migrate_from(&root.path().join("missing-cache"))
            .await
            .unwrap();
        assert_eq!(reopened.load(pet_id).await.unwrap().0, SPRITE_BYTES);
        assert_eq!(fs::read_dir(reopened.directory).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn new_pet_images_are_instance_local_and_persist_across_service_reopen() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first-data");
        let second = root.path().join("second-data");
        let first_pool = legacy_database().await;
        let second_pool = legacy_database().await;
        for (directory, pool) in [(&first, &first_pool), (&second, &second_pool)] {
            fs::create_dir(directory).unwrap();
            sqlx::raw_sql(MIGRATION).execute(pool).await.unwrap();
        }
        let first_id = PetImages {
            pool: &first_pool,
            directory: first.join("pets"),
        }
        .store(SPRITE_BYTES)
        .await
        .unwrap();
        let second_service = PetImages {
            pool: &second_pool,
            directory: second.join("pets"),
        };
        let second_id = second_service.store(SPRITE_BYTES).await.unwrap();
        assert!(matches!(
            second_service.load(first_id).await,
            Err(FileError::NotFound)
        ));
        assert!(!second.join("pets").join(first_id.to_string()).exists());
        let reopened = PetImages {
            pool: &first_pool,
            directory: first.join("pets"),
        };
        assert_eq!(reopened.load(first_id).await.unwrap().0, SPRITE_BYTES);
        assert!(matches!(
            reopened.load(second_id).await,
            Err(FileError::NotFound)
        ));
    }
}
