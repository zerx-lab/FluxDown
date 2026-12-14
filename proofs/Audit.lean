-- 在已构建的场景后加载。按独立规格逐项验收，不从候选证明反推验收条件。
open Lean Elab Command

def auditTheorem (decl : Name) : CommandElabM Unit := do
  let .thmInfo info ← getConstInfo decl | throwError "{decl} is not a theorem"
  let axioms ← collectAxioms decl
  for ax in axioms do
    unless [`propext, `Quot.sound, `Classical.choice].contains ax do
      throwError "{decl} depends on unapproved axiom {ax}"
  logInfo m!"{decl} : {info.type}\naxioms: {axioms}"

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

def auditScenario (root : Name) (paths requested : String) : CommandElabM Unit := do
  let env ← getEnv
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
