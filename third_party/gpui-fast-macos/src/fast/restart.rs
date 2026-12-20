// Modified by Longbridge for gpui-fast.
//! The script `Platform::restart` runs to relaunch the app once this process
//! has exited.
//!
//! Ported from zed-industries/zed#64377: the relaunch passes `-n` to `open`.
//! `kill -0` observes the kernel process table, which drops the old process
//! immediately, while `open` consults the LaunchServices registry, which is
//! updated asynchronously and can still list the old process as running.
//! Without `-n`, `open` treats the launch as a re-activation of that stale
//! entry, sends a reopen event to a process that no longer exists, and
//! launches nothing at all; on that path there is also no new process for
//! `--args` to reach.

/// Run by `/bin/bash -c` with the old process id as `$0`, the app path as
/// `$1` and the arguments to relaunch with after it.
pub(crate) const SCRIPT: &str = r#"
    while kill -0 $0 2> /dev/null; do
        sleep 0.1
    done
    app_path="$1"
    shift
    if (($# > 0)); then
        open -n "$app_path" --args "$@"
    else
        open -n "$app_path"
    fi
"#;

#[cfg(test)]
mod tests {
    use super::SCRIPT;

    #[test]
    fn relaunch_always_opens_a_new_instance() {
        let opens: Vec<&str> = SCRIPT
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with("open"))
            .collect();
        assert_eq!(opens.len(), 2);
        assert!(opens.iter().all(|line| line.starts_with("open -n ")));
    }
}
