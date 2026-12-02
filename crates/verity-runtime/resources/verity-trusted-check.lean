import Lean
open Lean Elab Term Meta
namespace VerityTrustedCheck
def checkSource (path : String) : TermElabM Unit := do
  let parsed <- Lean.Parser.testParseFile (<- getEnv) (System.FilePath.mk path)
  let header : Lean.Elab.HeaderSyntax := ⟨parsed[0]⟩
  for dependency in header.imports do
    let module := dependency.module.toString
    unless ["Init", "Lean", "Std"].any (fun root => module == root || module.startsWith (root ++ ".")) do
      throwError "unsupported Lean candidate import outside Init, Lean, Std: {module}"
  let allowed := ["Lean.Parser.Command.declaration", "Lean.Parser.Command.namespace",
    "Lean.Parser.Command.section",
    "Lean.Parser.Command.end", "Lean.Parser.Command.open", "Lean.Parser.Command.variable",
    "Lean.Parser.Command.universe", "Lean.Parser.Command.moduleDoc", "Lean.Parser.Command.eoi"]
  for command in parsed[1].getArgs do
    unless allowed.contains command.getKind.toString do
      throwError "unsupported Lean candidate command: {command.getKind}"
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
