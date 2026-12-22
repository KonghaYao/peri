use super::*;

const STAR: Mark = Mark {
    starred: true,
    archived: false,
};
const BOTH: Mark = Mark {
    starred: true,
    archived: true,
};

#[test]
fn restoring_an_archive_preserves_its_star_and_other_quests() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("session.json");
    assert!(read(&file)?.is_empty());
    update(&file, "Q1", Field::Star, true)?;
    update(&file, "Q1", Field::Archive, true)?;
    update(&file, "Q2", Field::Star, true)?;
    assert_eq!(update(&file, "Q1", Field::Archive, false)?, STAR);
    assert_eq!(
        read(&file)?,
        Marks::from([("Q1".into(), STAR), ("Q2".into(), STAR)])
    );
    update(&file, "Q2", Field::Star, false)?;
    assert_eq!(read(&file)?, Marks::from([("Q1".into(), STAR)]));
    Ok(())
}

#[test]
fn stale_windows_update_only_the_selected_flag() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("session.json");
    let first = read(&file)?.get("Q1").copied().unwrap_or_default();
    let second = read(&file)?.get("Q1").copied().unwrap_or_default();
    let first = update(&file, "Q1", Field::Star, !first.starred)?;
    assert_eq!(first, STAR);
    assert_eq!(update(&file, "Q1", Field::Archive, !second.archived)?, BOTH);
    assert_eq!(read(&file)?["Q1"], BOTH);
    let archived = Mark {
        starred: false,
        archived: true,
    };
    assert_eq!(update(&file, "Q1", Field::Star, !first.starred)?, archived);
    assert_eq!(read(&file)?["Q1"], archived);
    Ok(())
}

#[test]
fn a_damaged_store_is_not_replaced() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("session.json");
    fs::write(&file, b"{")?;
    let error =
        update(&file, "Q1", Field::Star, true).expect_err("invalid JSON should block an update");
    assert_eq!(error.to_string(), "invalid Quest marks file");
    assert_eq!(fs::read(&file)?, b"{");
    Ok(())
}

#[test]
fn a_busy_writer_fails_without_overwriting_or_blocking() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("session.json");
    update(&file, "Q1", Field::Star, true)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .open(file.with_extension("lock"))?;
    lock.try_lock()?;
    let error =
        update(&file, "Q2", Field::Archive, true).expect_err("a conflicting update must fail");
    assert_eq!(error.to_string(), "lock Quest marks for update");
    assert_eq!(read(&file)?, Marks::from([("Q1".into(), STAR)]));
    lock.unlock()?;
    drop(lock);
    update(&file, "Q2", Field::Archive, true)?;
    assert_eq!(read(&file)?.len(), 2);
    Ok(())
}

#[test]
fn invalid_identity_cannot_become_a_persistent_key() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("session.json");
    let error =
        update(&file, "Q1] user message", Field::Star, true).expect_err("reject non-ID text");
    assert_eq!(error.to_string(), "invalid Quest ID");
    assert!(!file.exists());
    assert_eq!(load(""), Ok(Marks::new()));
    assert_eq!(
        save("", "Q1", Field::Star, true),
        Err("missing Quest session ID".into())
    );
    Ok(())
}

// dirs uses the profile API rather than HOME on Windows.
#[cfg(unix)]
#[test]
fn marks_survive_a_restart_and_stay_scoped_to_the_session() -> Result<()> {
    const PHASE: &str = "PERI_QUEST_MARKS_TEST_PHASE";
    const SESSION: &str = "../../not/a/file";
    if let Ok(phase) = std::env::var(PHASE) {
        let dir = std::env::current_dir()?.join(".peri/quest-marks");
        assert_eq!(path(SESSION)?.parent(), Some(dir.as_path()));
        match phase.as_str() {
            "write" => {
                assert_eq!(load(SESSION), Ok(Marks::new()));
                assert_eq!(save(SESSION, "Q1", Field::Star, true), Ok(STAR));
                assert_eq!(save(SESSION, "Q1", Field::Archive, true), Ok(BOTH));
            }
            "restore" => {
                assert_eq!(load(SESSION), Ok(Marks::from([("Q1".into(), BOTH)])));
                assert_eq!(load("file"), Ok(Marks::new()));
                assert_eq!(save(SESSION, "Q1", Field::Archive, false), Ok(STAR));
                assert_eq!(save(SESSION, "Q1", Field::Star, false), Ok(Mark::default()));
            }
            "check" => assert_eq!(load(SESSION), Ok(Marks::new())),
            _ => anyhow::bail!("unexpected fixture phase"),
        }
        return Ok(());
    }
    let home = tempfile::tempdir()?;
    let dir = home.path().canonicalize()?;
    let (_, module) = module_path!()
        .split_once("::")
        .context("test module path")?;
    let name = format!("{module}::marks_survive_a_restart_and_stay_scoped_to_the_session");
    for phase in ["write", "restore", "check"] {
        let child = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", &name])
            .current_dir(&dir)
            .env("HOME", &dir)
            .env(PHASE, phase)
            .output()?;
        assert!(
            child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
            "{phase} failed: {child:?}"
        );
    }
    Ok(())
}
