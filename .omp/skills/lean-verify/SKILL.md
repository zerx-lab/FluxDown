---
name: lean-verify
description: >-
  项目内用 Lean 4 验证问答与实现。数学逻辑推理、算法设计或实现、业务规则与状态机不变量、边界计算、Rust 功能正确性和重构等价性可形式化时主动使用，也响应 /lean-verify、Lean、hax、Aeneas。纯事实查询、文案或视觉调整无需证明。
---

# Lean 验证

先从需求独立写出要证明的断言、输入范围、失败行为和环境假设。选择能回答原问题的最小命题，核对量词、单位、整数位宽、溢出、空输入和前置条件是否有解。避免只复述实现、缩小范围或用空前提通过。发现反例时给出具体输入和预期差异。证明失败本身不构成反例。

## 问答和手写模型

从仓库根目录走 CLI，无需启动 MCP 或后台服务。普通推理使用 `core`，标准输入写顶层定理 `answer`，脚本已导入 `Lean`。例如：

```bash
bash scripts/lean-verify.sh core <<'LEAN'
theorem answer (n : Nat) : n / 2 + (n - n / 2) = n := by omega
LEAN
```

需要 Mathlib 时换成 `math`，在输入开头按需 `import Mathlib.Tactic` 等。复用 `proofs/runtime` 的 Lake 依赖。初次使用先 `(cd proofs/runtime && lake exe cache get)`。根据 Lean 诊断和剩余目标修正证明，可用 `#check`、`#print`、`trace_state` 查看定义和目标。只执行已审查的代码，Lean 可运行任意 IO。

## Rust 实现

- 从根目录运行 `bash scripts/lean-verify.sh rust`。默认覆盖 `fluxdown_protocol::event::runtime_retained`。该命令重新提取、构建并检查 `runtime_retained_spec`。不能用它替代其他函数的证明。
- 新目标按根 `hax.toml` 的 `[scenario.runtime]` 建独立场景，`package` 填 Cargo 成员名，`include` 使用定义处完整路径，`output-dir` 从成员目录指向根 `proofs/<场景名>`。按需指定 features。根是虚拟 workspace，直接 `cargo hax into lean` 没有根包。运行 `cargo hax extract --locked <场景名>`，无需引入 `hax-lib`。
- 查看生成的 `<模块>/Extraction/Funs.lean`，确认被证明的是本次实际提取的函数，检查 `Assumptions/` 和 opaque 外部项。手写证明放 `<模块>/Verification/ProofObligations.lean` 并导入提取模块。保证根模块导入证明，按 `proofs/runtime/.gitignore` 排除可再生提取物。不要编辑提取结果。新场景首次可在包目录用 `lake exe cache get` 获取缓存。
- 最后运行 `bash scripts/lean-verify.sh rust <场景名> <模块> <完整定理名>`，修改 Rust 后重新运行。重构需证明原规格或前后提取结果等价。若依赖、并发、FFI 等无法提取，说明限制。可以验证抽象模型，仍需运行项目规定的实现测试。

## 验收

核对脚本打印的定理类型与原请求一致。只接受目标定理传递依赖中的 `propext`、`Quot.sound`、`Classical.choice`，禁用 `sorry`、`admit`、额外公理和跳过证明的捷径。脚本只审计指定定理，不能替代需求审查和可信环境。不要把单独的提取成功或 `lake build` 当作证明完成。

答复写明实际检查的性质、目标定理、结果和未覆盖假设。区分已证明的数学命题、手写模型、提取实现、反例、未证与不适用。事实依赖资料，性能依赖测量，不能用数学模型代替。
