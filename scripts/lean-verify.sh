#!/usr/bin/env bash
# 从仓库根目录或任意子目录调用。只执行已审查的本地 Lean 代码，不是沙箱。
set -euo pipefail
cd "$(dirname "$0")/.."

usage() {
  echo 'Usage: bash scripts/lean-verify.sh {core|math} < proof.lean' >&2
  echo '       bash scripts/lean-verify.sh rust [scenario Module theorem]' >&2
  exit 2
}

# 直接向 Lean 查询传递依赖。空文件、同名定义或依赖 sorryAx 的定理都不能通过。
audit() {
  printf '\n#check %s\n' "$1"
  cat <<EOF
run_cmd do
  let checkedTheorem := "$1".toName
  let .thmInfo _ ← Lean.getConstInfo checkedTheorem | throwError "{checkedTheorem} is not a theorem"
  let proofAxioms ← Lean.collectAxioms checkedTheorem
  for ax in proofAxioms do
    unless [\`propext, \`Quot.sound, \`Classical.choice].contains ax do
      throwError "{checkedTheorem} depends on unapproved axiom {ax}"
  Lean.logInfo m!"{checkedTheorem} axioms: {proofAxioms}"
EOF
}

case ${1:-} in
  core|math)
    [[ $# == 1 ]] || usage
    cd proofs/runtime
    runner=(lean)
    if [[ $1 == math ]]; then runner=(lake env lean); fi
    { echo 'import Lean'; cat; audit answer; } | "${runner[@]}" -DwarningAsError=true --stdin
    ;;
  rust)
    shift
    if [[ $# == 0 ]]; then set -- runtime Runtime runtime_retained_spec; fi
    [[ $# == 3 && $1 =~ ^[a-z][a-z0-9-]*$ && $2 =~ ^[A-Z][A-Za-z0-9]*$ && $3 =~ ^[A-Za-z_][A-Za-z0-9_.]*$ ]] || usage
    cargo hax extract --locked "$1"
    cd "proofs/$1"
    lake build "$2"
    { echo 'import Lean'; echo "import $2"; audit "$3"; } | lake env lean -DwarningAsError=true --stdin
    ;;
  *) usage ;;
esac
