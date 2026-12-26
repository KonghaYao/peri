//! Remote paths use POSIX rules even on a Windows host. Never call a local
//! canonicalizer on them. Containment of cwd does not sandbox arbitrary Bash.
use anyhow::{ensure, Context, Result};
use peri_acp_types::workspace_execution::BashRequest;

pub(super) struct Location {
    root: String,
    start: String,
}

fn validate(value: &str, absolute: bool) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.starts_with('/') == absolute
            && !value.contains("//")
            && !value.chars().any(char::is_control)
            && !value.split('/').any(|part| part == ".."),
        "invalid remote working directory"
    );
    Ok(())
}

pub(super) fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(super) fn parse_probe(bytes: &[u8]) -> Result<(String, String)> {
    let text = std::str::from_utf8(bytes).context("remote paths must be UTF-8")?;
    let (root, cwd) = text
        .strip_suffix('\n')
        .and_then(|s| s.split_once('\n'))
        .context("invalid Bash directory probe response")?;
    validate(root, true)?;
    validate(cwd, true)?;
    ensure!(
        within(root, cwd),
        "remote startDir escapes the workspace root"
    );
    Ok((root.into(), cwd.into()))
}

fn within(root: &str, path: &str) -> bool {
    root == "/" || root == path || path.strip_prefix(root).is_some_and(|s| s.starts_with('/'))
}

impl Location {
    pub(super) fn new(root: &str, start: &str) -> Result<Self> {
        validate(root, true)?;
        validate(start, false)?;
        Ok(Self {
            root: root.into(),
            start: start.into(),
        })
    }

    // Pin the physical paths, not only the spelling of a symlink. Force
    // physical cd and suppress CDPATH output on every independent invocation.
    fn enter(&self) -> String {
        format!(
            r#"unset CDPATH
builtin cd -Pe -- {} || {{ echo 'workspace root unavailable' >&2; exit 71; }}
_peri_root=$PWD
builtin cd -Pe -- "${{_peri_root%/}}/"{} || {{ echo 'workspace startDir unavailable' >&2; exit 72; }}
[[ $_peri_root == / || $PWD == "$_peri_root" || $PWD == "$_peri_root/"* ]] || {{ echo 'workspace startDir escapes root' >&2; exit 73; }}
"#,
            quote(&self.root),
            quote(&self.start)
        )
    }

    pub(super) fn probe(&self) -> String {
        let mut script = self.enter();
        script.push_str("builtin printf '%s\\n%s\\n' \"$_peri_root\" \"$PWD\"\n");
        script
    }

    pub(super) fn script(&self, root: &str, cwd: &str, request: &BashRequest) -> Result<String> {
        ensure!(!request.script.contains('\0'), "NUL in Bash program");
        let mut script = self.enter();
        script.push_str(&format!(
            "[[ $_peri_root == {} && $PWD == {} ]] || {{ echo 'workspace directory changed' >&2; exit 74; }}\n",
            quote(root), quote(cwd),
        ));
        if let Some(path) = &request.cwd {
            let absolute = path.starts_with('/');
            validate(path, absolute)?;
            if absolute {
                ensure!(within(root, path), "command cwd outside workspace root");
            }
            // A bare "-" asks Bash to use OLDPWD. Make relative paths explicit.
            let literal = if absolute {
                quote(path)
            } else {
                format!("./{}", quote(path))
            };
            script.push_str(&format!(r#"builtin cd -Pe -- {} || {{ echo 'command cwd unavailable' >&2; exit 75; }}
[[ $_peri_root == / || $PWD == "$_peri_root" || $PWD == "$_peri_root/"* ]] || {{ echo 'command cwd escapes root' >&2; exit 76; }}
"#, literal));
        }
        // Only the authorized program is evaluated. Quoting it as one complete
        // argument prevents its first command reading subsequent lines on stdin.
        script.push_str("unset _peri_root\nbuiltin eval -- ");
        script.push_str(&quote(&request.script));
        script.push('\n');
        Ok(script)
    }
}
