import NewtInteraction.Terminal

/- Finite witnesses shared with the Rust terminal tests. Regenerate from
   formal/ using lake env lean --run NewtInteraction/TerminalCases.lean.
   No Lean installation is needed to replay them with cargo test. -/
namespace NewtInteraction.Terminal

private def cases : List (List String) := Id.run do
  let mut rows := []
  for armed in [true, false] do
    let initial : View := ⟨102, 29, 0, 1, armed, 0, fun key => key == 2⟩
    for keys in [[], [2], [3], [2, 3], [3, 2], [2, 2], [3, 3], [3, 2, 3], [2, 3, 2, 3]] do
      let view := (keys.map Read.toggle).foldl read initial
      rows := ["review", String.join (keys.map toString), toString armed,
               toString (view.opened 2), toString (view.opened 3),
               toString (confirm view true).isSome] :: rows
  for last in [0, 1, 2, 5, 13] do
    for top in [:last + 1] do
      rows := ["wheel", toString last, toString top, toString (step last top .older),
               toString (step last top .newer)] :: rows
  for cols in [29, 30, 55, 56, 102] do
    for height in [9, 10, 20, 21, 57] do
      rows := ["banner", toString cols, toString height, toString (banner cols height)] :: rows
  for mono in [true, false] do
    for body in [false, true] do
      for expanded in [false, true] do
        rows := ["mark", toString mono, toString body, toString expanded,
                 "[" ++ glyph mono (mark body expanded) ++ "]"] :: rows
  for cols in [28, 80, 102] do
    for reader in [false, true] do
      for original in [cols - 2, cols - 1, cols, cols + 1] do
        rows := ["fit", toString cols, toString reader, toString original,
                 toString (fits cols reader original)] :: rows
  for parts in [["keep  | a pipe", "", "  +literal"], ["  alpha", "beta  ", "東 💻"],
                ["one very long line with many soft wraps", "", "", "end"]] do
    let source := String.intercalate "\n" parts
    let projected := copy (parts.map fun s => ⟨['❯', ' '], s.toList, 4, true⟩)
    rows := ["copy", source.replace "\n" "\\n", (String.ofList projected).replace "\n" "\\n"] :: rows
  return rows.reverse

def witnesses : String :=
  String.join (cases.map fun row => String.intercalate "\t" row ++ "\n")

end NewtInteraction.Terminal

def main : IO Unit := IO.print NewtInteraction.Terminal.witnesses
