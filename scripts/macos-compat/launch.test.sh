#!/bin/bash
# Use real LLDB and stand-alone command-line fixtures. Run on a native macOS test host.
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d /tmp/fluxdown-launch-test.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT

arch=$(uname -m)
version=$(/usr/bin/env SYSTEM_VERSION_COMPAT=0 /usr/bin/sw_vers -productVersion)
other_arch=arm64
if [ "$arch" = arm64 ]; then other_arch=x86_64; fi
app="$work/FluxDown's \"Test\".app"
helper="$app/Contents/Helpers/FluxDownAgent.app/Contents/MacOS"
mkdir -p "$app/Contents/MacOS" "$helper"

check_failure() {
  local message=$1
  shift
  if output=$(bash "$script_dir/launch.sh" "$@" 2>&1); then
    printf 'Unexpected launch success:\n%s\n' "$output" >&2
    exit 1
  fi
  if ! grep -Fq -- "$message" <<< "$output"; then
    printf 'Missing diagnostic %s:\n%s\n' "$message" "$output" >&2
    exit 1
  fi
}

check_failure 'Usage:'
check_failure 'invalid expected macOS version' "$app" "$arch" "$version."
check_failure 'expected native' "$app" "$other_arch" "$version"
check_failure 'expected macOS' "$app" "$arch" 999
FLUXDOWN_LAUNCH_TIMEOUT_SECS=0 check_failure 'timeout must be' "$app" "$arch" "$version"
check_failure 'missing or non-executable bundle member' "$app" "$arch" "$version"

xcrun clang -x c - -o "$work/fixture" -DMAIN_MARKER='"'"$work/main-executed"'"' <<'C'
#include <stdio.h>
int main(void) {
  FILE *marker = fopen(MAIN_MARKER, "w");
  if (marker) fclose(marker);
  return 0;
}
C
/usr/bin/strip "$work/fixture"
/usr/bin/codesign --force --sign - "$work/fixture"
cp "$work/fixture" "$app/Contents/MacOS/fluxdown-desktop"
for name in fluxdown-agent fluxdownd fluxdown_nmh; do
  cp "$work/fixture" "$helper/$name"
done
output=$(bash "$script_dir/launch.sh" "$app" "$arch" "${version%%.*}")
for name in fluxdown-desktop fluxdown-agent fluxdownd fluxdown_nmh; do
  grep -Fq "PASS: $name reached LC_MAIN" <<< "$output"
done
[ ! -e "$work/main-executed" ]

printf '#!/bin/bash\nexit 0\n' > "$app/Contents/MacOS/fluxdown-desktop"
check_failure 'fluxdown-desktop has no readable LC_MAIN' "$app" "$arch" "$version"

# Replace the dylib with a loadable file lacking the program's required data import.
printf 'int required_data = 23;\n' | xcrun clang -dynamiclib -x c - -o "$work/libfixture.dylib"
printf 'extern int required_data; int main(void) { return required_data; }\n' |
  xcrun clang -x c - -x none "$work/libfixture.dylib" -o "$app/Contents/MacOS/fluxdown-desktop"
printf 'int other_data = 23;\n' | xcrun clang -dynamiclib -x c - -o "$work/libfixture.dylib"
check_failure 'fluxdown-desktop did not complete the LC_MAIN probe' "$app" "$arch" "$version"
grep -Fq 'required_data' <<< "$output"

xcrun clang -x c - -o "$app/Contents/MacOS/fluxdown-desktop" <<'C'
#include <unistd.h>
__attribute__((constructor)) static void before_main(void) { _exit(0); }
int main(void) { return 0; }
C
check_failure 'process exited before LC_MAIN (status 0)' "$app" "$arch" "$version"

xcrun clang -x c - -o "$app/Contents/MacOS/fluxdown-desktop" <<'C'
#include <stdio.h>
#include <unistd.h>
__attribute__((constructor)) static void before_main(void) {
  fputs("fixture waiting in constructor\n", stderr);
  fflush(stderr);
  for (;;) pause();
}
int main(void) { return 0; }
C
FLUXDOWN_LAUNCH_TIMEOUT_SECS=5 check_failure 'fluxdown-desktop timed out after 5s' "$app" "$arch" "$version"
grep -Fq 'fixture waiting in constructor' <<< "$output"

printf 'macOS launch regression fixtures passed\n'
