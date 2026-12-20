use futures::StreamExt;

use super::*;

const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn cas_key_maps_a_lowercase_digest_into_two_level_shards() {
    let key = cas_key(DIGEST).expect("valid digest");
    assert_eq!(
        key,
        "01/23/456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    );
    assert!(valid_cas_key(&key));

    let uppercase = DIGEST.to_uppercase();
    let too_long = format!("{DIGEST}0");
    let slash = format!("{DIGEST}/");
    let space = format!("{} ", &DIGEST[..63]);
    for invalid in [
        String::new(),
        "short".to_owned(),
        uppercase,
        too_long,
        "g123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned(),
        slash,
        space,
    ] {
        assert!(cas_key(&invalid).is_none(), "{invalid}");
    }
}

#[test]
fn valid_cas_key_accepts_only_three_hex_segments() {
    let key = cas_key(DIGEST).expect("key");
    assert!(valid_cas_key(&key));
    for invalid in [
        "",
        "01/23",
        "01/23/",
        "01/2/456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "01/23/456789abcdef0123456789abcdef0123456789abcdef0123456789abcde",
        "01/23/456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef/",
        "01/23/456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef",
        "../23/456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "01/23/../6789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "01/23/456789abcdef0123456789abcdef0123456789abcdef0123456789abcde-",
    ] {
        assert!(!valid_cas_key(invalid), "{invalid}");
    }
}

#[test]
fn parse_range_supports_closed_open_and_suffix_byte_windows() {
    assert_eq!(
        parse_range("bytes=0-4", 10).expect("closed"),
        BlobRange {
            offset: 0,
            length: 5
        }
    );
    assert_eq!(
        parse_range("bytes=5-", 10).expect("open ended"),
        BlobRange {
            offset: 5,
            length: 5
        }
    );
    assert_eq!(
        parse_range("bytes=-3", 10).expect("suffix"),
        BlobRange {
            offset: 7,
            length: 3
        }
    );
    assert_eq!(
        parse_range("bytes=9-9", 10).expect("single byte"),
        BlobRange {
            offset: 9,
            length: 1
        }
    );
    assert_eq!(
        parse_range("bytes=0-100", 10).expect("end clamped to size"),
        BlobRange {
            offset: 0,
            length: 10
        }
    );
    assert_eq!(
        parse_range("bytes=-100", 10).expect("suffix clamped to size"),
        BlobRange {
            offset: 0,
            length: 10
        }
    );
    assert_eq!(
        parse_range("  Bytes = 2 - 3 ", 10).expect("case and whitespace"),
        BlobRange {
            offset: 2,
            length: 2
        }
    );
}

#[test]
fn parse_range_rejects_multi_interval_foreign_units_and_unsatisfiable_windows() {
    for value in [
        "",
        "bytes",
        "bytes=",
        "bytes=-",
        "bytes=0-1,2-3",
        "items=0-1",
        "bytes=a-b",
        "bytes=1.5-2",
        "bytes=+1-2",
        "bytes=-0",
        "bytes=10-",
        "bytes=10-20",
        "bytes=5-4",
        "bytes=184467440737095516160-",
    ] {
        let error = parse_range(value, 10).expect_err(value);
        assert!(
            matches!(error, BlobError::RangeNotSatisfied),
            "{value}: {error}"
        );
    }
    for value in ["bytes=0-0", "bytes=0-", "bytes=-1"] {
        assert!(
            matches!(
                parse_range(value, 0).expect_err("empty blob"),
                BlobError::RangeNotSatisfied
            ),
            "{value}"
        );
    }
}

#[tokio::test]
async fn empty_blob_stream_is_an_empty_ok_stream() {
    let mut stream = empty_blob_stream();
    assert!(stream.next().await.is_none());
}

#[test]
fn blob_error_messages_stay_internal_and_carry_no_details() {
    assert_eq!(BlobError::NotFound.to_string(), "artifact blob not found");
    assert_eq!(
        BlobError::RangeNotSatisfied.to_string(),
        "requested byte range is not satisfiable"
    );
    assert!(BlobError::Unavailable("backend failed".to_owned())
        .to_string()
        .contains("backend failed"));
}
