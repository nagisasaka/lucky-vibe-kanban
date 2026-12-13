fn main() {
    // sqlx::migrate! embeds existing files. Track additions to the directory too.
    println!("cargo:rerun-if-changed=migrations");
}
