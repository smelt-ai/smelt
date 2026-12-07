use super::*;

fn temp_root(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("smelt-file-fetch-{name}-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    root
}

fn state(path: &str, size: u64, modified: Option<i64>) -> FetchState {
    FetchState {
        path: path.into(),
        size,
        modified,
        fetched: 0,
        chunk: 0,
    }
}

#[test]
fn local_path_keeps_the_file_name_and_changes_with_the_version() {
    let cache = FetchCache {
        root: PathBuf::from("/cache"),
        budget: 0,
    };
    let a = cache.local_path("m1", &state("/v/demo.mp4", 10, Some(1)));
    assert_eq!(a.file_name().unwrap(), "demo.mp4");
    assert_eq!(
        a,
        cache.local_path("m1", &state("/v/demo.mp4", 10, Some(1)))
    );
    assert_ne!(
        a,
        cache.local_path("m1", &state("/v/demo.mp4", 10, Some(2)))
    );
    assert_ne!(
        a,
        cache.local_path("m1", &state("/v/demo.mp4", 11, Some(1)))
    );
    assert_ne!(
        a,
        cache.local_path("m2", &state("/v/demo.mp4", 10, Some(1)))
    );
    assert_eq!(
        cache
            .local_path("m1", &state("C:\\v\\clip.MOV", 1, None))
            .file_name()
            .unwrap(),
        "clip.MOV"
    );
    assert_eq!(
        cache
            .local_path("m1", &state("/", 1, None))
            .file_name()
            .unwrap(),
        "file"
    );
}

#[test]
fn prune_drops_least_recently_used_entries_until_the_download_fits() {
    let root = temp_root("prune");
    let entry = |name: &str, bytes: usize, age_secs: u64| {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.bin");
        fs::write(&file, vec![0u8; bytes]).unwrap();
        fs::File::options()
            .append(true)
            .open(&file)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(age_secs))
            .unwrap();
        dir
    };
    let oldest = entry("a", 40, 300);
    let middle = entry("b", 40, 200);
    let newest = entry("c", 40, 100);
    let keep = entry("keep", 10, 1000);

    // 现有 130，要再放 30，上限 100：删最旧的 a、b 后剩 50 + 30。
    prune(&root, 100, 30, &keep);
    assert!(!oldest.exists());
    assert!(!middle.exists());
    assert!(newest.exists());
    assert!(keep.exists(), "the entry being downloaded is never pruned");

    // 放得下就不动。
    prune(&root, 1000, 30, &keep);
    assert!(newest.exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn finish_renames_the_part_or_creates_an_empty_file() {
    let root = temp_root("finish");
    let part = root.join("a.txt.part");
    let local = root.join("a.txt");
    fs::write(&part, b"hi").unwrap();
    finish(&part, &local).unwrap();
    assert!(!part.exists());
    assert_eq!(fs::read(&local).unwrap(), b"hi");

    let empty = root.join("empty.txt");
    finish(&root.join("empty.txt.part"), &empty).unwrap();
    assert_eq!(fs::read(&empty).unwrap(), b"");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn chunk_size_follows_the_last_chunk_speed() {
    // 2 秒左右收完一段：1 MB/s 下一段 2 MB。
    assert_eq!(
        next_chunk(1024 * 1024, Duration::from_secs(1)),
        2 * 1024 * 1024
    );
    // 很慢也不低于 1 MB，很快也不超过 64 MB。
    assert_eq!(next_chunk(10, Duration::from_secs(10)), MIN_CHUNK_BYTES);
    assert_eq!(
        next_chunk(u64::MAX / 4, Duration::from_millis(1)),
        MAX_CHUNK_BYTES
    );
}
