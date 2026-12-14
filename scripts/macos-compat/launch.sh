#!/bin/bash
# Check the packaged executables on the macOS version they must support.
set -euo pipefail

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

if [ "$#" -ne 3 ]; then
  cat >&2 <<'USAGE'
Usage: bash scripts/macos-compat/launch.sh <FluxDown.app> <x86_64|arm64> <major[.minor[.patch]]>
Run on native macOS with Xcode or Command Line Tools and permission to debug local processes.
Supply a debuggable package. For ad-hoc signing, run package_gpui_macos.sh without
MACOS_SIGN_IDENTITY and MACOS_CERT_P12_PATH. Hardened Runtime can block LLDB unless the
executables have the com.apple.security.get-task-allow entitlement. The probe never re-signs the app.
FLUXDOWN_LAUNCH_TIMEOUT_SECS sets the timeout per executable (1–600, default 45).
USAGE
  exit 2
fi

app=$1
arch=$2
expected_version=$3
timeout=${FLUXDOWN_LAUNCH_TIMEOUT_SECS:-45}
version_pattern='^(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*)){0,2}$'
case "$arch" in
  x86_64|arm64) ;;
  *) fail "expected architecture must be x86_64 or arm64 (got $arch)" ;;
esac
[[ "$expected_version" =~ $version_pattern ]] || fail "invalid expected macOS version: $expected_version"
[[ "$timeout" =~ ^[1-9][0-9]{0,2}$ ]] && [ "$timeout" -le 600 ] || fail 'timeout must be 1–600 seconds'

[ "$(/usr/bin/uname -s)" = Darwin ] || fail 'run on native macOS'
translated=$(/usr/sbin/sysctl -in sysctl.proc_translated) || fail 'could not check for Rosetta translation'
case "$translated" in
  ''|0) ;; # Catalina on Intel has no proc_translated sysctl.
  1) fail 'Rosetta is active; run from a native arm64 shell' ;;
  *) fail "unexpected proc_translated value: $translated" ;;
esac
actual_arch=$(/usr/bin/uname -m)
[ "$actual_arch" = "$arch" ] || fail "expected native $arch; found $actual_arch"
actual_version=$(/usr/bin/env SYSTEM_VERSION_COMPAT=0 /usr/bin/sw_vers -productVersion)
[[ "$actual_version" =~ $version_pattern ]] || fail "invalid macOS product version: $actual_version"
IFS=. read -r major minor patch <<< "$actual_version"
normalized_version="$major.${minor:-0}.${patch:-0}"
case "$normalized_version" in
  "$expected_version"|"$expected_version".*) ;;
  *) fail "expected macOS $expected_version; found $actual_version" ;;
esac

# Pass paths via the environment so spaces and quotes never reach LLDB's command parser.
case "$app" in /*) ;; *) app="$PWD/$app" ;; esac
[ -d "$app" ] || fail "app bundle not found: $app"
helper="$app/Contents/Helpers/FluxDownAgent.app/Contents/MacOS"
executables=("$app/Contents/MacOS/fluxdown-desktop" "$helper/fluxdown-agent" "$helper/fluxdownd" "$helper/fluxdown_nmh")
for binary in "${executables[@]}"; do
  [ -f "$binary" ] && [ -x "$binary" ] || fail "missing or non-executable bundle member: $binary"
done
lldb=$(/usr/bin/xcrun --find lldb) || fail 'LLDB is unavailable; select compatible Xcode or Command Line Tools'
otool=$(/usr/bin/xcrun --find otool) || fail 'otool is unavailable; select compatible Xcode or Command Line Tools'

work=$(/usr/bin/mktemp -d "${TMPDIR:-/tmp}/fluxdown-launch.XXXXXXXX")
watchdog=
cleanup() {
  if [ -n "$watchdog" ]; then
    kill -TERM "$watchdog" 2>/dev/null || true
    wait "$watchdog" || true
  fi
  /bin/rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

/bin/cat > "$work/probe.py" <<'PY'
from __future__ import print_function

import os
import sys
import lldb


def probe():
    debugger = lldb.debugger
    debugger.SetAsync(False)
    arch = os.environ["FLUXDOWN_PROBE_ARCH"]
    error = lldb.SBError()
    target = debugger.CreateTarget(os.environ["FLUXDOWN_PROBE_BINARY"],
                                   arch + "-apple-macosx", None, False, error)
    if error.Fail() or not target.IsValid():
        raise RuntimeError("LLDB could not load native target: %s" % error)

    # Release builds strip symbols. An SBAddress tracks the entry across ASLR.
    module = target.GetModuleAtIndex(0)
    if not module.IsValid() or (module.GetTriple() or "").split("-")[0] != arch:
        raise RuntimeError("LLDB did not select the native %s slice" % arch)
    entry = module.GetObjectFileEntryPointAddress()
    if not entry.IsValid() or not entry.GetSection().IsValid():
        raise RuntimeError("LLDB could not resolve the executable's LC_MAIN entry")
    breakpoint = target.BreakpointCreateBySBAddress(entry)
    if breakpoint.GetNumLocations() != 1:
        raise RuntimeError("LLDB could not set a unique LC_MAIN breakpoint")

    launch = lldb.SBLaunchInfo(None)
    launch.SetLaunchFlags(0)
    launch.SetDetachOnError(False)
    launch.SetEnvironmentEntries(["PATH=/usr/bin:/bin"], False)
    if not launch.AddOpenFileAction(0, "/dev/null", True, False):
        raise RuntimeError("LLDB could not redirect process stdin")
    if not launch.AddOpenFileAction(2, os.environ["FLUXDOWN_PROBE_STDERR"], False, True):
        raise RuntimeError("LLDB could not capture process stderr")

    try:
        process = target.Launch(launch, error)
        if error.Fail() or not process.IsValid():
            raise RuntimeError("LLDB launch failed: %s" % error)
        state = process.GetState()
        if state == lldb.eStateExited:
            raise RuntimeError("process exited before LC_MAIN (status %s): %s" %
                               (process.GetExitStatus(), process.GetExitDescription() or "no exit description"))
        if state == lldb.eStateStopped:
            thread = process.GetSelectedThread()
            entry_pc = entry.GetLoadAddress(target)
            if (entry_pc != lldb.LLDB_INVALID_ADDRESS
                    and thread.IsValid() and thread.GetStopReason() == lldb.eStopReasonBreakpoint
                    and thread.GetStopReasonDataCount() >= 2
                    and thread.GetStopReasonDataAtIndex(0) == breakpoint.GetID()
                    and thread.GetFrameAtIndex(0).GetPC() == entry_pc):
                return
            debugger.HandleCommand("thread backtrace")
            raise RuntimeError("stopped before LC_MAIN: %s" %
                               (thread.GetStopDescription(512) or "unknown stop reason"))
        raise RuntimeError("unexpected process state before LC_MAIN: %s" %
                           debugger.StateAsCString(state))
    finally:
        process = target.GetProcess()
        if process.IsValid() and process.GetState() not in (lldb.eStateInvalid, lldb.eStateUnloaded,
                                                            lldb.eStateExited, lldb.eStateDetached):
            error = process.Kill()
            if error.Fail():
                raise RuntimeError("LLDB could not terminate the process: %s" % error)


try:
    probe()
except RuntimeError as error:
    print(str(error), file=sys.stderr)
else:
    # LLDB can exit 0 even when its embedded Python raises an exception.
    with open(os.environ["FLUXDOWN_PROBE_RESULT"], "w") as result:
        result.write("LC_MAIN reached\n")
PY

# Catalina has Perl but no system timeout command. Kill LLDB on timeout, leaving
# debugserver alive to kill its launched inferior when the connection drops.
/bin/cat > "$work/watchdog.pl" <<'PERL'
use strict;
use warnings;
use Errno qw(EINTR);

my $seconds = shift @ARGV;
my $pid = fork();
defined($pid) or die "fork: $!\n";
if (!$pid) {
    exec { $ARGV[0] } @ARGV or die "exec $ARGV[0]: $!\n";
}
my $interrupted = 0;
for my $signal ([ALRM => 124], [HUP => 129], [INT => 130], [TERM => 143]) {
    $SIG{$signal->[0]} = sub {
        $interrupted ||= $signal->[1];
        kill 'KILL', $pid;
    };
}
alarm $seconds;
my $waited;
do { $waited = waitpid($pid, 0); } while ($waited < 0 && $! == EINTR);
my $status = $?;
alarm 0;
exit $interrupted if $interrupted;
$waited == $pid or die "waitpid: $!\n";
exit(($status & 127) ? 128 + ($status & 127) : $status >> 8);
PERL

printf 'Testing %s on native macOS %s\n' "$arch" "$actual_version"
for binary in "${executables[@]}"; do
  name=${binary##*/}
  # Exclude LC_UNIXTHREAD-only programs: an arbitrary entry is not evidence of reaching main.
  if ! "$otool" -arch "$arch" -l "$binary" | /usr/bin/awk '$1 == "cmd" && $2 == "LC_MAIN" { main = 1 } END { exit !main }'; then
    fail "$name has no readable LC_MAIN load command for $arch"
  fi
  stderr="$work/$name.stderr"
  result="$work/$name.result"
  : > "$stderr"
  FLUXDOWN_PROBE_BINARY="$binary" FLUXDOWN_PROBE_ARCH="$arch" FLUXDOWN_PROBE_SOURCE="$work/probe.py" \
    FLUXDOWN_PROBE_STDERR="$stderr" FLUXDOWN_PROBE_RESULT="$result" \
    /usr/bin/perl "$work/watchdog.pl" "$timeout" "$lldb" --batch --no-lldbinit \
      -o 'settings set target.load-script-from-symbol-file false' \
      -o 'script import os; exec(compile(open(os.environ["FLUXDOWN_PROBE_SOURCE"], "rb").read(), "fluxdown-launch", "exec"))' \
      > "$work/$name.lldb.log" 2>&1 </dev/null &
  watchdog=$!
  status=0
  wait "$watchdog" || status=$?
  watchdog=
  if [ "$status" -ne 0 ] || [ ! -s "$result" ]; then
    /bin/cat "$work/$name.lldb.log" "$stderr" >&2
    [ "$status" -ne 124 ] || fail "$name timed out after ${timeout}s before completing the LC_MAIN probe"
    printf '%s\n' 'If macOS denied debugging, use a debuggable ad-hoc package and check your Developer Tools permissions.' >&2
    fail "$name did not complete the LC_MAIN probe (LLDB exit $status); see dyld/debugger diagnostics above"
  fi
  printf 'PASS: %s reached LC_MAIN; terminated before main executed\n' "$name"
done
