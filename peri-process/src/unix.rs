use std::io;
use std::os::unix::process::CommandExt;

pub(super) fn prepare(command: &mut std::process::Command) {
    // SAFETY: This process-group query has no pointer or ownership preconditions.
    let inherited_group = unsafe { libc::getpgrp() };
    // SAFETY: The numeric process ID is only queried; this syscall accepts missing processes and reports an error.
    let inherited_session = unsafe { libc::getsid(0) };
    // A PID namespace can hide the parent's group/session (reported as 0). Forcing
    // process_group(0) would make the child its own group leader, after which
    // setsid() always fails with EPERM inside the namespace. Leave the child in
    // the inherited group; it is not a leader and setsid() can still succeed.
    if inherited_group > 0 {
        command.process_group(inherited_group);
    }
    // SAFETY: The post-fork callback uses only async-signal-safe session/group syscalls and constructs errors from numeric codes.
    unsafe {
        command.pre_exec(move || {
            if inherited_session > 0 && libc::getsid(0) != inherited_session {
                return Err(io::Error::from_raw_os_error(libc::EPERM));
            }
            if inherited_group > 0
                && libc::getpgrp() == libc::getpid()
                && libc::setpgid(0, inherited_group) == -1
            {
                return Err(io::Error::last_os_error());
            }
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(test)]
#[path = "unix_test.rs"]
mod tests;
