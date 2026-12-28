/-
  Interaction laws for the terminal presenter. Positions increase towards
  the newest row. A row's payload is the display-approved source, after
  redaction. The host measures terminal cells and supplies the split points.
  The proofs quantify over all such splits, including empty lines.
-/
namespace NewtInteraction.Terminal

inductive Direction where | older | newer
  deriving Repr, DecidableEq

def step (last top : Nat) : Direction → Nat
  | .older => min last (top - 1)
  | .newer => min last (top + 1)

theorem wheel_stays_in_bounds (last top : Nat) (d : Direction) :
    step last top d ≤ last := by
  cases d <;> exact Nat.min_le_left _ _

theorem wheel_is_one_row (last top : Nat) (h : top ≤ last) :
    step last top .older + (if top = 0 then 0 else 1) = top ∧
    step last top .newer = top + (if top = last then 0 else 1) := by
  simp only [step]
  split <;> split <;> omega

theorem wheel_round_trip (last top : Nat) (h : top < last) :
    step last (step last top .newer) .older = top := by
  simp only [step]
  omega

/-- A terminal may reclaim one native scrollbar column on entering the reader. -/
def textWidth (cols : Nat) (reader : Bool) : Nat := cols - reader.toNat

def fits (cols : Nat) (reader : Bool) (original : Nat) : Bool :=
  decide (cols - 1 ≤ original ∧ original ≤ textWidth cols reader)

theorem shared_rail_preserves_fit (cols : Nat) :
    textWidth (cols + 1) true = textWidth cols false ∧
    fits (cols + 1) true cols = true ∧ fits cols false cols = true := by
  simp [fits, textWidth]

inductive Mark where | plain | closed | opened
  deriving Repr, DecidableEq

def mark (hasBody expanded : Bool) : Mark :=
  if hasBody then (if expanded then .opened else .closed) else .plain

def glyph (mono : Bool) : Mark → String
  | .plain => ""
  | .closed => if mono then ">" else "▶"
  | .opened => if mono then "v" else "▼"

theorem only_bodies_have_controls (body expanded mono : Bool) :
    (glyph mono (mark body expanded) = "") ↔ body = false := by
  cases body <;> cases expanded <;> cases mono <;> decide

/-- Chrome and terminal padding are disjoint from selectable text.
    A hard break belongs to the row following it. -/
structure Row where
  cue : List Char
  source : List Char
  padding : Nat
  hard : Bool

def Row.cells (r : Row) : List Char :=
  r.cue ++ r.source ++ List.replicate r.padding ' '

def Row.payload (r : Row) : List Char :=
  (r.cells.drop r.cue.length).take r.source.length

theorem payload_excludes_chrome (r : Row) : r.payload = r.source := by
  simp [Row.payload, Row.cells, List.append_assoc]

def copy (rows : List Row) (prior : Bool := false) : List Char :=
  match rows with
  | [] => []
  | r :: rest => (if prior && r.hard then ['\n'] else []) ++ r.payload ++ copy rest true

theorem wrapping_preserves_copy (cue a b : List Char) (left right : Nat)
    (hard prior : Bool) (rest : List Row) :
    copy (⟨cue, a, left, hard⟩ :: ⟨[' ', ' '], b, right, false⟩ :: rest) prior =
    copy (⟨cue, a ++ b, right, hard⟩ :: rest) prior := by
  simp [copy, payload_excludes_chrome, List.append_assoc]

theorem hard_breaks_survive (a b : Row) (h : b.hard = true) :
    copy [a, b] = a.source ++ ['\n'] ++ b.source := by
  simp [copy, payload_excludes_chrome, h, List.append_assoc]

/-- The configured full header in a pinned frame with no competing modal. -/
def banner (cols rows : Nat) : Nat :=
  if 56 ≤ cols ∧ 21 ≤ rows then 8 else if 30 ≤ cols ∧ 10 ≤ rows then 3 else 1

/-- Opening a disclosure is a local reading operation. It cannot issue
    a decision, change a selected answer or visit a different focus. -/
structure View where
  cols : Nat
  rows : Nat
  focus : Nat
  choice : Nat
  armed : Bool
  top : Nat
  opened : Nat → Bool

inductive Read where
  | toggle (id : Nat)
  | tick (dir : Direction) (last : Nat)

def read (v : View) : Read → View
  | .toggle id => { v with opened := fun k => if k = id then !v.opened k else v.opened k }
  | .tick dir last => { v with top := step last v.top dir }

theorem fold_is_local (v : View) (id other : Nat) (h : other ≠ id) :
    (read v (.toggle id)).opened id = !v.opened id ∧
    (read v (.toggle id)).opened other = v.opened other := by
  simp [read, h]

theorem toggling_twice_restores (v : View) (id : Nat) :
    read (read v (.toggle id)) (.toggle id) = v := by
  cases v
  simp only [read, View.mk.injEq, true_and]
  funext k
  by_cases h : k = id <;> simp [h]

/-- Enter on a decision without a typed response can confirm only a
    visible, armed selection. A shared terminal starts unarmed. -/
def confirm (v : View) (visible : Bool) : Option Nat :=
  if visible && v.armed then some v.choice else none

theorem reading_preserves_confirmation (v : View) (actions : List Read) (visible : Bool) :
    confirm (actions.foldl read v) visible = confirm v visible := by
  induction actions generalizing v with
  | nil => rfl
  | cons a as ih =>
    rw [List.foldl_cons, ih]
    cases a <;> rfl

theorem reading_cannot_arm (v : View) (actions : List Read) (visible : Bool)
    (h : v.armed = false) : confirm (actions.foldl read v) visible = none := by
  rw [reading_preserves_confirmation]
  simp [confirm, h]

theorem hidden_choice_cannot_confirm (v : View) : confirm v false = none := by
  rfl

theorem reading_keeps_context (v : View) (actions : List Read) :
    let w := actions.foldl read v
    banner w.cols w.rows = banner v.cols v.rows ∧ w.focus = v.focus ∧ w.choice = v.choice := by
  induction actions generalizing v with
  | nil => simp
  | cons a as ih =>
    rw [List.foldl_cons]
    specialize ih (read v a)
    cases a <;> exact ih

/-- Visibility of the checklist for a particular proposal mount. -/
inductive Plan where
  | absent
  | proposed (mount : Nat)
  | released (mount : Nat)
  deriving DecidableEq, Repr

def approve (id : Nat) : Plan → Plan
  | .proposed mount => if mount = id then .released mount else .proposed mount
  | other => other

theorem release_requires_same_plan (id mount : Nat) :
    approve id (.proposed mount) = .released mount ↔ id = mount := by
  by_cases h : mount = id <;> simp [approve, h, Ne.symm]

theorem abandoned_stays_absent (late : List Nat) :
    late.foldl (fun p id => approve id p) Plan.absent = .absent := by
  induction late with
  | nil => rfl
  | cons _ _ ih => exact ih

end NewtInteraction.Terminal
