-- Loaded after `import Lean` by scripts/formal/main.ts.
namespace MacOS

abbrev Version := UInt32

theorem unsigned_version_order (minOS floor : Version) :
    minOS ≤ floor ↔ minOS.toNat ≤ floor.toNat := by rfl

structure Need where
  weak : Bool
  available : Bool
  deriving Lean.ToJson

def accepts (minOS floor : Version) (needs : List Need) : Bool :=
  decide (minOS ≤ floor) && needs.all (fun n => n.weak || n.available)

theorem accepts_iff (minOS floor : Version) (needs : List Need) :
    accepts minOS floor needs = true ↔
      minOS ≤ floor ∧ ∀ n ∈ needs, n.weak = false → n.available = true := by
  simp only [accepts, Bool.and_eq_true, decide_eq_true_eq, List.all_eq_true, Bool.or_eq_true]
  constructor
  · rintro ⟨version, imports⟩
    exact ⟨version, fun n mem strong => (imports n mem).resolve_left (by simp [strong])⟩
  · rintro ⟨version, imports⟩
    refine ⟨version, fun n mem => ?_⟩
    cases weak : n.weak with
    | false => exact Or.inr (imports n mem weak)
    | true => exact Or.inl rfl

theorem missing_strong_rejected (minOS floor : Version) (needs : List Need) (n : Need)
    (mem : n ∈ needs) (strong : n.weak = false) (missing : n.available = false) :
    accepts minOS floor needs = false := by
  rw [Bool.eq_false_iff]
  intro ok
  have available := ((accepts_iff minOS floor needs).mp ok).2 n mem strong
  exact Bool.noConfusion (missing.symm.trans available)

theorem weak_imports_ignored (minOS floor : Version) (before weakImports after : List Need)
    (weak : ∀ n ∈ weakImports, n.weak = true) :
    accepts minOS floor (before ++ weakImports ++ after) = accepts minOS floor (before ++ after) := by
  have safe : weakImports.all (fun n => n.weak || n.available) = true := by
    exact List.all_eq_true.mpr (fun n mem => by simp [weak n mem])
  simp [accepts, List.all_append, safe]

inductive Arch where
  | x86_64 | arm64
  deriving DecidableEq

def floor : Arch → Version
  | .x86_64 => 0x000a0f07
  | .arm64 => 0x000b0000

-- IOKit/IOKitLib.h declares kIOMainPortDefault available since macOS 12.0.
def kIOMainPortDefault (atVersion : Version) : Need :=
  ⟨false, decide ((0x000c0000 : Version) ≤ atVersion)⟩

theorem main_port_symbol_rejected (arch : Arch) (minOS : Version) (otherImports : List Need) :
    accepts minOS (floor arch) (kIOMainPortDefault (floor arch) :: otherImports) = false := by
  apply missing_strong_rejected _ _ _ (kIOMainPortDefault (floor arch)) (by simp) rfl
  cases arch <;> decide

inductive Program where
  | desktop | agent | daemon | nmh
  deriving DecidableEq

abbrev Cell := Arch × Program

def expectedCells (requested : List Arch) : List Cell :=
  requested.flatMap fun arch => [(arch, .desktop), (arch, .agent), (arch, .daemon), (arch, .nmh)]

theorem required_cell_iff (requested : List Arch) (arch : Arch) (program : Program) :
    (arch, program) ∈ expectedCells requested ↔ arch ∈ requested := by
  cases program <;> simp [expectedCells, List.mem_flatMap]

structure Slice where
  minOS : Version
  needs : List Need

-- `none` records a missing or unreadable input, including tool or parse failures.
def acceptsCell (cell : Cell) : Option Slice → Bool
  | none => false
  | some slice => accepts slice.minOS (floor cell.1) slice.needs

theorem acceptsCell_iff (cell : Cell) (input : Option Slice) :
    acceptsCell cell input = true ↔ ∃ slice, input = some slice ∧
      slice.minOS ≤ floor cell.1 ∧ ∀ n ∈ slice.needs, n.weak = false → n.available = true := by
  cases input <;> simp [acceptsCell, accepts_iff]

-- The caller supplies the expected architecture/program product for this package.
def acceptsRelease (expected : List Cell) (rows : List (Cell × Option Slice)) : Bool :=
  let seen := rows.map Prod.fst
  decide (expected ≠ []) && decide expected.Nodup && decide seen.Nodup &&
    expected.all (fun cell => decide (cell ∈ seen)) && seen.all (fun cell => decide (cell ∈ expected)) &&
    rows.all (fun (cell, input) => acceptsCell cell input)

theorem acceptsRelease_iff (expected : List Cell) (rows : List (Cell × Option Slice)) :
    acceptsRelease expected rows = true ↔
      expected ≠ [] ∧ expected.Nodup ∧ (rows.map Prod.fst).Nodup ∧
      (∀ cell, cell ∈ expected ↔ cell ∈ rows.map Prod.fst) ∧
      ∀ row ∈ rows, ∃ slice, row.2 = some slice ∧ slice.minOS ≤ floor row.1.1 ∧
        ∀ n ∈ slice.needs, n.weak = false → n.available = true := by
  simp only [acceptsRelease, Bool.and_eq_true, decide_eq_true_eq, List.all_eq_true, and_assoc]
  constructor
  · rintro ⟨nonempty, expectedUnique, seenUnique, complete, exactCells, checked⟩
    exact ⟨nonempty, expectedUnique, seenUnique, fun cell => ⟨complete cell, exactCells cell⟩,
      fun row mem => (acceptsCell_iff row.1 row.2).mp (checked row mem)⟩
  · rintro ⟨nonempty, expectedUnique, seenUnique, exactCells, checked⟩
    exact ⟨nonempty, expectedUnique, seenUnique, fun cell => (exactCells cell).mp,
      fun cell => (exactCells cell).mpr, fun row mem => (acceptsCell_iff row.1 row.2).mpr (checked row mem)⟩

theorem malformed_matrix_rejected (expected : List Cell) (rows : List (Cell × Option Slice))
    (invalid : expected = [] ∨ ¬expected.Nodup ∨ ¬(rows.map Prod.fst).Nodup ∨
      ∃ cell, ¬(cell ∈ expected ↔ cell ∈ rows.map Prod.fst)) : acceptsRelease expected rows = false := by
  rw [Bool.eq_false_iff]
  intro ok
  obtain ⟨nonempty, expectedUnique, seenUnique, exactCells, _⟩ := (acceptsRelease_iff expected rows).mp ok
  rcases invalid with empty | duplicateExpected | duplicateSeen | ⟨cell, mismatch⟩
  · exact nonempty empty
  · exact duplicateExpected expectedUnique
  · exact duplicateSeen seenUnique
  · exact mismatch (exactCells cell)

theorem missing_required_cell_rejected (requested : List Arch) (rows : List (Cell × Option Slice))
    (arch : Arch) (program : Program) (required : arch ∈ requested)
    (missing : (arch, program) ∉ rows.map Prod.fst) :
    acceptsRelease (expectedCells requested) rows = false := by
  rw [Bool.eq_false_iff]
  intro ok
  have exactCells := ((acceptsRelease_iff (expectedCells requested) rows).mp ok).2.2.2.1
  have expected := (required_cell_iff requested arch program).mpr required
  exact missing ((exactCells (arch, program)).mp expected)

theorem missing_input_rejected (expected : List Cell) (rows : List (Cell × Option Slice))
    (cell : Cell) (missing : (cell, none) ∈ rows) : acceptsRelease expected rows = false := by
  rw [Bool.eq_false_iff]
  intro ok
  obtain ⟨_, _, _, _, checked⟩ := (acceptsRelease_iff expected rows).mp ok
  obtain ⟨slice, impossible, _⟩ := checked (cell, none) missing
  change (none : Option Slice) = some slice at impossible
  cases impossible

-- mach/port.h defines MACH_PORT_NULL as 0. IOKit/IOKitLib.h documents the
-- named global as a synonym for NULL. IOServiceGetMatchingServices interprets
-- that sentinel as the current default main port, which need not itself be 0.
structure AppleSDKContract where
  nullPort : UInt32
  namedDefault : UInt32
  null_port_value : nullPort = 0
  named_default_alias : namedDefault = nullPort

def matchingServices (sdk : AppleSDKContract) (defaultPort : UInt32)
    (lookup : UInt32 → Criteria → Result) (port : UInt32) (criteria : Criteria) : Result :=
  lookup (if port = sdk.nullPort then defaultPort else port) criteria

theorem default_port_equivalent (sdk : AppleSDKContract) (defaultPort : UInt32)
    (lookup : UInt32 → Criteria → Result) (criteria : Criteria) :
    matchingServices sdk defaultPort lookup 0 criteria =
      matchingServices sdk defaultPort lookup sdk.namedDefault criteria ∧
    matchingServices sdk defaultPort lookup 0 criteria = lookup defaultPort criteria := by
  simp [matchingServices, sdk.named_default_alias, sdk.null_port_value]

-- pthread.h supplies these availability boundaries. The C wrapper inherits weak
-- imports from clang for APIs newer than the deployment target.
inductive WriteMode where
  | thread | callback
  deriving DecidableEq

def introduced : WriteMode → Version
  | .thread => 0x000b0000
  | .callback => 0x000b0400

def publishMode (os : Version) (supported : Bool) (requested : WriteMode) : Option WriteMode :=
  if os < introduced .thread || !supported then none
  else match requested with
    | .thread => some .thread
    | .callback => if os < introduced .callback then none else some .callback

theorem publish_iff (os : Version) (supported : Bool) (requested actual : WriteMode) :
    publishMode os supported requested = some actual ↔
      supported = true ∧ actual = requested ∧ introduced requested ≤ os := by
  by_cases early : os < introduced .thread
  · have both : ∀ mode, ¬introduced mode ≤ os := by
      intro mode
      change os.toNat < 720896 at early
      cases mode
      · change ¬720896 ≤ os.toNat
        omega
      · change ¬721920 ≤ os.toNat
        omega
    simp [publishMode, early, both]
  have thread : introduced .thread ≤ os := Nat.le_of_not_gt (show ¬os.toNat < 720896 from early)
  cases requested <;> cases actual <;> cases supported <;>
    by_cases late : os < introduced .callback <;>
    simp [publishMode, early, thread, late] <;>
    change ¬os.toNat < 721920 at late <;> change 721920 ≤ os.toNat <;> omega

theorem missing_callback_never_downgrades (os : Version) (supported : Bool)
    (unavailable : os < introduced .callback) :
    publishMode os supported .callback = none := by
  simp [publishMode, unavailable]

theorem version_pack_order (a b c x y z : Nat)
    (hb : b < 256) (hc : c < 256) (hy : y < 256) (hz : z < 256) :
    a * 65536 + b * 256 + c ≤ x * 65536 + y * 256 + z ↔
      a < x ∨ a = x ∧ (b < y ∨ b = y ∧ c ≤ z) := by
  omega

-- Model the gather operation independently of allocation and the kernel write.
-- A successful pwrite of n bytes commits exactly the corresponding vector prefix.
def gather (acc : List UInt8) : List (List UInt8) → List UInt8
  | [] => acc
  | buf :: rest => gather (acc ++ buf) rest

theorem gather_order (acc : List UInt8) (buffers : List (List UInt8)) :
    gather acc buffers = acc ++ buffers.flatten := by
  induction buffers generalizing acc with
  | nil => simp [gather]
  | cons buf rest ih => simp [gather, ih, List.append_assoc]

theorem short_write_prefix (buffers : List (List UInt8)) (written : Nat) :
    (gather [] buffers).take written = buffers.flatten.take written ∧
    (gather [] buffers).drop written = buffers.flatten.drop written := by
  simp [gather_order]

structure DecisionCase where
  minOS : Nat
  floor : Nat
  needs : List Need
  accepted : Bool
  deriving Lean.ToJson

-- All ordered pairs include <, =, and >, actual floors and neighbors, and
-- values on both sides of the signed overflow boundary. Check all lists of
-- length zero, one and two over the four (weak, available) combinations.
def decisionCases : List DecisionCase :=
  let versions := [0, 0x000a0f06, floor .x86_64, 0x000a0f08, floor .arm64,
    0x000b0001, 0x000c0000, 0x7fffffff, 0x80000000, 0xffffffff]
  let imports : List Need := [⟨false, false⟩, ⟨false, true⟩, ⟨true, false⟩, ⟨true, true⟩]
  let lists := [[]] ++ imports.map (fun n => [n]) ++ imports.flatMap (fun n => imports.map (fun m => [n, m]))
  versions.flatMap fun minOS =>
    versions.flatMap fun targetFloor =>
      lists.map fun needs => ⟨minOS.toNat, targetFloor.toNat, needs, accepts minOS targetFloor needs⟩

end MacOS
