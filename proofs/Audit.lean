-- 在已构建的场景后加载。按独立规格逐项验收，不从候选证明反推验收条件。
open Lean Elab Command

def auditDependencies (decl : Name) (report := false) : CommandElabM Unit := do
  let axioms ← collectAxioms decl
  for ax in axioms do
    unless [`propext, `Quot.sound, `Classical.choice].contains ax do
      throwError "{decl} depends on unapproved axiom {ax}"
  if report then logInfo m!"axioms: {axioms}"

def auditTheorem (decl : Name) : CommandElabM Unit := do
  let .thmInfo info ← getConstInfo decl | throwError "{decl} is not a theorem"
  logInfo m!"{decl} : {info.type}"
  auditDependencies decl true

def requireOrigin (decl prefixName : Name) : CommandElabM Unit := do
  let env ← getEnv
  let some idx := env.getModuleIdxFor? decl | throwError "no module for {decl}"
  unless prefixName.isPrefixOf env.header.moduleNames[idx.toNat]! do
    throwError "{decl} does not come from {prefixName}"

def checkContract (spec proof : Name) : CommandElabM Unit := do
  let .defnInfo contract ← getConstInfo spec | throwError "missing contract {spec}"
  let some (.thmInfo thm) := (← getEnv).find? proof | throwError "missing theorem {proof}"
  unless contract.type.isProp do throwError "{spec} must be a closed proposition"
  unless ← liftTermElabM (Lean.Meta.isDefEq thm.type contract.value) do
    throwError "contract mismatch: {proof} must prove {spec} : {contract.value}"
  auditTheorem proof

-- 名单只包含补齐的标准库方法。即使本次提取不使用某个方法，也检查它的语义证明。
def auditModels (root : Name) : CommandElabM Unit := do
  let env ← getEnv
  let models := [`CoreModels.core.cmp.Ord.min, `CoreModels.core.cmp.Ord.max, `CoreModels.core.cmp.Ord.clamp]
  for model in models do
    requireOrigin model `Foundation.ScalarOrd
    let .defnInfo _ ← getConstInfo model | throwError "invalid model {model}"
  for law in [`CoreModels.core.scalar_min, `CoreModels.core.scalar_max, `CoreModels.core.scalar_clamp,
              `CoreModels.core.signed_min, `CoreModels.core.signed_max, `CoreModels.core.signed_clamp] do
    requireOrigin law `Foundation.ScalarOrd
    auditTheorem law
  for mod in env.header.moduleNames, data in env.header.moduleData do
    let shared := (`Foundation).isPrefixOf mod
    let assumed := (root ++ `Assumptions).isPrefixOf mod
    unless shared || assumed || (root ++ `Extraction).isPrefixOf mod do continue
    for entry in data.constants do
      match entry with
      | .axiomInfo _ | .opaqueInfo _ => throwError "unapproved external declaration {entry.name} in {mod}"
      | .defnInfo d =>
        if (shared || assumed) && !models.contains d.name &&
            !(← liftCoreM (isAutoDeclOrPrivate_Internal d.name)) then
          throwError "unregistered model {d.name} in {mod}"
        auditDependencies d.name
      | .thmInfo thm => auditDependencies thm.name
      | _ => pure ()

def auditScenario (root : Name) (paths requested : String) : CommandElabM Unit := do
  let env ← getEnv
  auditModels root
  let targets := (paths.splitOn " ").map String.toName
  for target in targets do
    let .defnInfo _ ← getConstInfo target | throwError "{target} is not a definition"
    requireOrigin target (root ++ `Extraction)
  let mut missing := targets
  let mut checked : NameSet := {}
  let mut found := requested.isEmpty
  for mod in env.header.moduleNames, data in env.header.moduleData do
    unless (root ++ `Spec).isPrefixOf mod do continue
    for entry in data.constants do
      let .defnInfo spec := entry | continue
      unless spec.type.isProp && (root ++ `Spec).isPrefixOf spec.name do continue
      let proof := spec.name.replacePrefix (root ++ `Spec) root
      let some idx := env.getModuleIdxFor? proof | throwError "missing theorem {proof} for {spec.name}"
      let source := env.header.moduleNames[idx.toNat]!
      unless (root ++ `Verification).isPrefixOf source || (root ++ `Invariants).isPrefixOf source do
        throwError "{proof} must come from Verification or Invariants"
      checkContract spec.name proof
      checked := checked.insert proof
      let refs := spec.value.getUsedConstants
      missing := missing.filter fun target => !refs.contains target
      if proof == requested.toName then found := true
  -- 新增的辅助定理尚未成为验收条件时，也不能把额外公理带进证明层。
  for mod in env.header.moduleNames, data in env.header.moduleData do
    unless (root ++ `Verification).isPrefixOf mod || (root ++ `Invariants).isPrefixOf mod do continue
    for entry in data.constants do
      let .thmInfo thm := entry | continue
      if checked.contains thm.name || (← liftCoreM (isAutoDeclOrPrivate_Internal thm.name)) then continue
      auditTheorem thm.name
  unless missing.isEmpty do throwError "{root}: missing contracts for {missing}"
  unless found do throwError "{requested} is not a registered theorem"
