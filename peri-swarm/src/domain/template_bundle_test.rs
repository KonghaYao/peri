use super::TemplateBundleError as Error;
use super::*;

fn file(path: &str, bytes: &[u8]) -> InlineSeedFile {
    InlineSeedFile::new(path.to_owned(), bytes.to_vec()).unwrap()
}

#[test]
fn matches_fixed_vectors_byte_for_byte() {
    let empty_bytes = b"PERI-SWARM-BUNDLE\0\0\x01\0\0\0\0\0\0";
    let one_record = b"\0\0\0\x10/workspace/a.txt\0\0\0\x05hello";
    let two_records =
        b"\0\0\0\x10/workspace/a.txt\0\0\0\x05hello\0\0\0\x10/workspace/b.bin\0\0\0\x03\0\x01\xff";
    for (files, expected_bytes, len, digest, seed) in [
        (
            vec![],
            empty_bytes.to_vec(),
            26,
            "586f993686914701fb4b4e0cfcf925233abc8f1eee4031d260e66b1b080d12c0",
            "808dd94a42f8aec187f2a1f12d3587cf355834afde1f2cdb80c6b5a98d04d04c",
        ),
        (
            vec![file("/workspace/a.txt", b"hello")],
            [&empty_bytes[..25], b"\x01", one_record].concat(),
            55,
            "bd66c6a67800a6c42d29b4688af22d8ff25ae52618546fed8313b8f520ca253c",
            "369eab5c6e21cfd461288dcbace0f250fc76b9f0a5e63f186e75e3c70aa645d4",
        ),
        (
            vec![
                file("/workspace/b.bin", b"\0\x01\xff"),
                file("/workspace/a.txt", b"hello"),
            ],
            [&empty_bytes[..25], b"\x02", two_records].concat(),
            82,
            "08e261817f532c7dfcb1975799a05ee319d6489f4d811a75806b3854c29614fc",
            "81142ff030a10f9be785c9e8cfc79f09af038788d9986b242dc4e881c2eb2e95",
        ),
    ] {
        let bundle = TemplateBundle::new(files).unwrap();
        let encoded = bundle.encode();
        assert_eq!(encoded.len(), len);
        assert_eq!(encoded, expected_bytes);
        assert_eq!(bundle_sha256(&encoded), digest);
        assert_eq!(bundle.seed_sha256(), seed);

        let decoded = TemplateBundle::decode(&encoded).unwrap();
        assert_eq!(decoded.encode(), encoded);
        assert_eq!(decoded.seed_sha256(), seed);
        assert_eq!(decoded.manifest(), bundle.manifest());
        if len == 82 {
            assert_eq!(decoded.files()[1].path(), "/workspace/b.bin");
            assert_eq!(decoded.files()[1].data(), b"\0\x01\xff");
            assert_eq!(decoded.manifest()[0].size_bytes, 5);
            assert_eq!(decoded.manifest()[1].size_bytes, 3);
            assert_eq!(
                decoded.manifest()[0].sha256,
                "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
            );
        }
    }
}

#[test]
fn order_is_ascii_and_permutations_of_50_files_keep_both_digests() {
    let files = || (0..50).map(|i| file(&format!("/workspace/{i}"), &[]));
    let first = TemplateBundle::new(files().collect()).unwrap();
    let second = TemplateBundle::new(files().rev().collect()).unwrap();
    let first_bytes = first.encode();
    let second_bytes = second.encode();
    assert_eq!(first.files()[2].path(), "/workspace/10");
    assert_eq!(first_bytes, second_bytes);
    assert_eq!(bundle_sha256(&first_bytes), bundle_sha256(&second_bytes));
    assert_eq!(first.seed_sha256(), second.seed_sha256());
    assert_eq!(
        TemplateBundle::decode(&first_bytes).unwrap().files().len(),
        50
    );
}

#[test]
fn changing_one_byte_changes_both_digests() {
    let first = TemplateBundle::new(vec![file("/workspace/a", &[0, 0xff])]).unwrap();
    let second = TemplateBundle::new(vec![file("/workspace/a", &[0, 0xfe])]).unwrap();
    assert_ne!(
        bundle_sha256(&first.encode()),
        bundle_sha256(&second.encode())
    );
    assert_ne!(first.seed_sha256(), second.seed_sha256());
}

// 用于构造不可能由编码器输出的测试输入。
fn raw_bundle(records: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut bytes = b"PERI-SWARM-BUNDLE\0\0\x01\0\0".to_vec();
    bytes.extend_from_slice(&(records.len() as u32).to_be_bytes());
    for (path, data) in records {
        bytes.extend_from_slice(&(path.len() as u32).to_be_bytes());
        bytes.extend_from_slice(path);
        bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
        bytes.extend_from_slice(data);
    }
    bytes
}

#[test]
fn rejects_bad_headers_truncation_trailing_bytes_and_count_mismatches() {
    let encoded = raw_bundle(&[(b"/workspace/a", b"hi")]);
    for i in 0..encoded.len() {
        assert!(TemplateBundle::decode(&encoded[..i]).is_err());
    }
    for (offset, value) in [(0, b'A'), (19, 2), (21, 1), (25, 0), (25, 2)] {
        let mut invalid = encoded.clone();
        invalid[offset] = value;
        assert_eq!(
            TemplateBundle::decode(&invalid).err(),
            Some(Error::InvalidEncoding)
        );
    }
    let mut trailing = encoded;
    trailing.push(0);
    assert_eq!(
        TemplateBundle::decode(&trailing).err(),
        Some(Error::InvalidEncoding)
    );
}

#[test]
fn rejects_noncanonical_order_exact_and_folded_duplicates_and_parent_conflicts() {
    for (paths, error) in [
        (vec!["/workspace/b", "/workspace/A"], Error::UnsortedPaths),
        (vec!["/workspace/a", "/workspace/a"], Error::DuplicatePath),
        (vec!["/workspace/A", "/workspace/a"], Error::DuplicatePath),
        (
            vec!["/workspace/A", "/workspace/A-B", "/workspace/a/child"],
            Error::ParentPathConflict,
        ),
    ] {
        let records: Vec<(&[u8], &[u8])> = paths.iter().map(|p| (p.as_bytes(), &[][..])).collect();
        assert_eq!(
            TemplateBundle::decode(&raw_bundle(&records)).err(),
            Some(error)
        );
        if error != Error::UnsortedPaths {
            let files = paths.iter().rev().map(|p| file(p, &[])).collect();
            assert_eq!(TemplateBundle::new(files).err(), Some(error));
        }
    }
}

#[test]
fn enforces_file_batch_count_and_object_budgets() {
    assert_eq!(MAX_BUNDLE_BYTES, 4_399_530);
    let too_many = (0..51)
        .map(|i| file(&format!("/workspace/{i}"), &[]))
        .collect();
    assert_eq!(
        TemplateBundle::new(too_many).err(),
        Some(Error::TooManyFiles)
    );
    let records = [(b"/workspace/a".as_slice(), &[][..]); 51];
    assert_eq!(
        TemplateBundle::decode(&raw_bundle(&records)).err(),
        Some(Error::TooManyFiles)
    );

    let max = vec![0; MAX_FILE_BYTES];
    let one_over = vec![0; MAX_FILE_BYTES + 1];
    assert!(TemplateBundle::decode(&raw_bundle(&[(b"/workspace/a", &max)])).is_ok());
    assert_eq!(
        TemplateBundle::decode(&raw_bundle(&[(b"/workspace/a", &one_over)])).err(),
        Some(Error::FileTooLarge)
    );
    assert_eq!(
        InlineSeedFile::new("/workspace/a".to_owned(), one_over).err(),
        Some(Error::FileTooLarge)
    );
    assert_eq!(
        TemplateBundle::decode(&raw_bundle(&[
            (b"/workspace/a", &max),
            (b"/workspace/b", &[0])
        ]))
        .err(),
        Some(Error::BatchTooLarge)
    );
    assert_eq!(
        TemplateBundle::new(vec![file("/workspace/a", &max), file("/workspace/b", &[0])]).err(),
        Some(Error::BatchTooLarge)
    );
    assert_eq!(
        TemplateBundle::decode(&vec![0; MAX_BUNDLE_BYTES + 1]).err(),
        Some(Error::BundleTooLarge)
    );
}

#[test]
fn enforces_the_template_path_subset() {
    let longest = format!(
        "/workspace/{}{}",
        format!("{}/", "a".repeat(255)).repeat(15),
        "b".repeat(245)
    );
    assert_eq!(longest.len(), MAX_PATH_BYTES);
    assert!(InlineSeedFile::new(longest.clone(), vec![]).is_ok());
    assert!(InlineSeedFile::new(format!("/workspace/{}z", "x/".repeat(127)), vec![]).is_ok());
    for invalid in [
        "/workspace",
        "outside",
        "/workspace/a//b",
        "/workspace/a/../b",
        "/workspace/a\\b",
        "/workspace/a\0b",
        "/workspace/.Codex/file",
        "/workspace/.managed-agents-test/file",
        "/workspace/a/.hidden",
        "/workspace/a/x.",
        "/workspace/OuTPuTs/file",
        "/workspace/a/ClAuDe.md",
        "/workspace/agents.MD",
        "/workspace/a b",
        "/workspace/非ASCII",
        &format!("/workspace/{}", "x".repeat(256)),
        &format!("/workspace/{}z", "x/".repeat(128)),
        &format!("{longest}b"),
    ] {
        assert_eq!(
            InlineSeedFile::new(invalid.to_owned(), vec![]).err(),
            Some(Error::InvalidPath)
        );
        assert_eq!(
            TemplateBundle::decode(&raw_bundle(&[(invalid.as_bytes(), &[])])).err(),
            Some(Error::InvalidPath)
        );
    }
    assert_eq!(
        TemplateBundle::decode(&raw_bundle(&[(b"/workspace/\xff", &[])])).err(),
        Some(Error::InvalidPath)
    );
    assert!(InlineSeedFile::new("/workspace/here/_ok-file.2".to_owned(), vec![]).is_ok());
}

#[test]
fn accepts_only_canonical_standard_base64() {
    let path = "/workspace/a.bin";
    assert_eq!(
        InlineSeedFile::from_base64(path.to_owned(), "AAH/")
            .unwrap()
            .data(),
        [0, 1, 0xff]
    );
    assert!(InlineSeedFile::from_base64(path.to_owned(), "")
        .unwrap()
        .data()
        .is_empty());
    for invalid in ["AAH_", "Zg", "Zg===", "Zh==", "Zg==\n", " Zg=="] {
        assert_eq!(
            InlineSeedFile::from_base64(path.to_owned(), invalid).err(),
            Some(Error::InvalidBase64)
        );
    }
}

#[test]
fn persisted_manifest_uses_the_same_layout_and_checks_digests() {
    let bundle =
        TemplateBundle::new(vec![file("/workspace/b", &[]), file("/workspace/a", b"a")]).unwrap();
    let mut manifest = bundle.manifest();
    assert!(validate_manifest(&manifest).is_ok());
    manifest.reverse();
    assert_eq!(validate_manifest(&manifest), Err(Error::UnsortedPaths));
    manifest.reverse();
    manifest[1].sha256.make_ascii_uppercase();
    assert_eq!(validate_manifest(&manifest), Err(Error::InvalidDigest));
    assert!(
        serde_json::from_value::<TemplateManifestEntry>(serde_json::json!({
            "path": "/workspace/a", "size_bytes": 1, "sha256": "", "data": ""
        }))
        .is_err()
    );
}
