import Lean
open Lean Elab Term Meta
namespace VerityTrustedCheck
partial def containsIdent (stx : Syntax) (target : Name) : Bool :=
  (stx.isIdent && stx.getId == target) || stx.getArgs.any (fun arg => containsIdent arg target)
partial def findImportPos (stx : Syntax) (target : Name) : Option String.Pos :=
  if stx.getKind == `Lean.Parser.Module.import then
    if containsIdent stx target then stx.getPos? else none
  else
    stx.getArgs.findSome? (fun arg => findImportPos arg target)
def checkSource (path : String) : TermElabM Unit := do
  let contents <- IO.FS.readFile (System.FilePath.mk path)
  let fileMap := FileMap.ofString contents
  let posOf (pos? : Option String.Pos) : Nat × Nat :=
    match pos? with
    | some offset =>
      let pos := fileMap.toPosition offset
      (pos.line, pos.column + 1)
    | none => (1, 1)
  let parsed <- Lean.Parser.testParseFile (<- getEnv) (System.FilePath.mk path)
  let header : Lean.Elab.HeaderSyntax := ⟨parsed[0]⟩
  for dependency in header.imports do
    let module := dependency.module.toString
    unless ["Init", "Lean", "Std"].any (fun root => module == root || module.startsWith (root ++ ".")) do
      let (line, col) := posOf (findImportPos parsed[0] dependency.module)
      throwError "VERITY_PREFLIGHT|unsupported_import|{path}|{line}|{col}|{module}"
  let allowed := ["Lean.Parser.Command.declaration", "Lean.Parser.Command.namespace",
    "Lean.Parser.Command.section",
    "Lean.Parser.Command.end", "Lean.Parser.Command.open", "Lean.Parser.Command.variable",
    "Lean.Parser.Command.universe", "Lean.Parser.Command.moduleDoc", "Lean.Parser.Command.eoi"]
  for command in parsed[1].getArgs do
    unless allowed.contains command.getKind.toString do
      let (line, col) := posOf command.getPos?
      throwError "VERITY_PREFLIGHT|unsupported_command|{path}|{line}|{col}|{command.getKind}"
def check (name : Name) (statement : Syntax) (allowed : List String) : TermElabM Unit := do
  let actual := (<- getConstInfo name).type
  let expected <- elabType statement
  unless <- isDefEq actual expected do
    throwError "Lean statement check failed: type mismatch"
  let axioms <- collectAxioms name
  for dependency in axioms do
    if dependency.toString == "sorryAx" || !allowed.contains dependency.toString then
      throwError "unauthorized Lean axiom"
  logInfo m!"'{name}' depends on axioms: {axioms.qsort Name.lt |>.map MessageData.ofConstName |>.toList}"
end VerityTrustedCheck
