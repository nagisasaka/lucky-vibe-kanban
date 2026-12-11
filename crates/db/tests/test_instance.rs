//! Opt-in proof for the contributor entry point, using a disposable parent fixture.
use std::path::PathBuf;

use sqlite_test_init as _;

#[tokio::test]
async fn contributor_test_entry_keeps_parent_database_untouched() {
    let Some(parent) = std::env::var_os("LVK_TEST_PARENT_INSTANCE") else {
        return; // Ordinary raw Cargo callers need not use the contributor entry.
    };
    let parent = PathBuf::from(parent).canonicalize().unwrap();
    let marker = parent.join("data/db.v2.sqlite");
    let before = std::fs::read(&marker).unwrap();
    let instance = PathBuf::from(std::env::var_os("LVK_INSTANCE_DIR").unwrap());
    assert!(instance.is_absolute());
    assert!(
        instance
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("lvk-dev-cargo-test-instance-")
    );
    assert!(!instance.starts_with(&parent));
    assert!(!parent.starts_with(&instance));
    let expected = instance.join("data/db.v2.sqlite");
    // Resolve before connecting: a failed isolation check must never open the parent DB.
    assert_eq!(
        utils::assets::asset_dir_path()
            .unwrap()
            .join("db.v2.sqlite"),
        expected
    );
    let db = db::DBService::new().await.unwrap();
    let databases: Vec<(i64, String, String)> = sqlx::query_as("PRAGMA database_list")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    let actual = &databases
        .iter()
        .find(|(_, name, _)| name == "main")
        .unwrap()
        .2;
    assert_eq!(PathBuf::from(actual), expected);
    db.pool.close().await;
    assert_eq!(std::fs::read(marker).unwrap(), before);
}
