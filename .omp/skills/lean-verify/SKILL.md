---
name: lean-verify
description: >-
  每次开发界定证明范围。算法、业务规则、边界、重构、项目记忆与数学推理用 Lean 4，Rust 实现用 hax。响应 /lean-verify、Lean、Aeneas。
---

# Lean 验证

先从需求独立写出要证明的断言、输入范围、失败行为和环境假设。选择能回答原问题的最小命题，核对量词、单位、整数位宽、溢出、空输入和前置条件是否有解。避免只复述实现、缩小范围或用空前提通过。发现反例时给出具体输入和预期差异。证明失败本身不构成反例。

## 问答和手写模型

从仓库根目录走 CLI，无需启动 MCP 或后台服务。普通推理使用 `core`，标准输入写顶层定理 `answer`，脚本已导入 `Lean`。例如：

```bash
task formal:core <<'LEAN'
theorem answer (n : Nat) : n / 2 + (n - n / 2) = n := by omega
LEAN
```

需要 Mathlib 时换成 `task formal:math`，在输入开头按需 `import Mathlib.Tactic` 等。初次运行 `task formal:setup` 准备 `proofs/foundation` 共享依赖。根据 Lean 诊断修正证明，可用 `#check`、`#print`、`trace_state` 查看目标。只执行已审查的代码，Lean 可运行任意 IO。

## 开发与记忆

- 开发验证开始时先运行 `task formal:dev`，默认检查相对 `origin/main` 分叉点的生产 Rust 变更。用 `task formal:dev BASE=HEAD` 只检查工作区。输出「待核对验证依据」并以非零退出时，逐项核对改动，即使已调整提取清单。该命令仅用 Git 和 Bun，正式证明由 `task formal` 验收。

- 对照需求和本次变更逐项检查新增、修改、删除及受影响调用方。可提取的 Rust 逻辑用 hax，修复覆盖出错条件，重构保留原规格或证等价。无法提取的并发、FFI、外部依赖等明确假设，证明可抽出的模型，另测实现。纯事实、文案或视觉调整无需证明。未证须说明原因，不得缩小规格、删除证明或用无关定理充数。
- `hax.toml` 是提取范围的唯一清单。检查 `Extraction/Funs.lean`、`Assumptions/` 和 opaque 项，不手改生成物。在 `<模块>/Spec/` 写 `模块.Spec.性质名 : Prop`，直接引用提取定义并量化完整输入及返回值。在 `Verification/` 或 `Invariants/` 证明同名 `模块.性质名`，根模块导入证明。涉及决定时区分 `proofs/Policy.lean` 的纯模型和实际提取边界。
- 运行 `task formal` 检查记忆、提取、构建、逐命题验收和变异反例。`task formal:rust -- delivery` 单跑场景。`FORMAL_BASE=HEAD task formal` 同时检查核心 Rust 工作区差异，未提取的调用点需说明测试与未证边界。自动化编排走 Taskfile，复杂逻辑用 Bun + TS。
- `task formal:guard -- BASE HEAD` 检查受保护路径与决定。PR 由基准提交的独立工作流读取 Git 对象，普通改动沿用原规格。变更规格、工具、假设、决定或有未覆盖核心改动时，核对依据，独立维护者在 GitHub 批准当前提交后重跑。删除或弱化保证须有用户决定。同步撤销见 `rule://agent-docs-maintenance`。

## 验收

核对脚本打印的定理类型与原请求一致。只接受目标定理传递依赖中的 `propext`、`Quot.sound`、`Classical.choice`，禁用 `sorry`、`admit`、额外公理和跳过证明的捷径。脚本只审计指定定理，不能替代需求审查和可信环境。不要把单独的提取成功或 `lake build` 当作证明完成。

答复写明实际检查的性质、目标定理、结果和未覆盖假设。区分已证明的数学命题、手写模型、提取实现、反例、未证与不适用。事实依赖资料，性能依赖测量，不能用数学模型代替。
