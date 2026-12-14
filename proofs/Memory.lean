import Lean

-- 主题和证明目标共用一条约束。两侧必须一一对应，允许重新排序。
def Aligned (keys entries : List Nat) : Prop :=
  keys.Nodup ∧ entries.Nodup ∧ ∀ k, k ∈ keys ↔ k ∈ entries

def checkPairs (keys entries : List Nat) : Bool :=
  decide keys.Nodup && decide entries.Nodup &&
    keys.all (fun k => entries.contains k) && entries.all (fun k => keys.contains k)

theorem aligned_of_check {keys entries : List Nat} (ok : checkPairs keys entries = true) :
    Aligned keys entries := by
  simp only [checkPairs, Bool.and_eq_true, decide_eq_true_eq, List.all_eq_true,
    List.contains_iff_mem] at ok
  obtain ⟨⟨⟨hk, he⟩, forward⟩, backward⟩ := ok
  exact ⟨hk, he, fun k => ⟨forward k, backward k⟩⟩

-- 模型只接收已核实的单主题决定。原位修订只换内容，主题身份不变。
def revise (k : Nat) (keep : Bool) (items : List Nat) : List Nat :=
  if keep then k :: items.filter (· != k) else items.filter (· != k)

theorem revise_mem (k x : Nat) (keep : Bool) (items : List Nat) :
    x ∈ revise k keep items ↔ if x = k then keep = true else x ∈ items := by
  by_cases h : x = k <;> cases keep <;> simp [revise, h]

theorem revise_unique (k : Nat) (keep : Bool) {items : List Nat} (h : items.Nodup) :
    (revise k keep items).Nodup := by
  cases keep <;> simp [revise] <;> exact h.filter (fun x => x != k)

theorem revise_spec {keys entries : List Nat} (h : Aligned keys entries) (k : Nat) (keep : Bool) :
    Aligned (revise k keep keys) (revise k keep entries) ∧
    (k ∈ revise k keep keys ↔ keep = true) ∧
    ∀ x, x ≠ k → (x ∈ revise k keep keys ↔ x ∈ keys) := by
  refine ⟨⟨revise_unique k keep h.1, revise_unique k keep h.2.1, ?_⟩, ?_, ?_⟩
  · intro x
    rw [revise_mem, revise_mem, h.2.2 x]
  · simp [revise_mem]
  · intro x hx
    simp [revise_mem, hx]
