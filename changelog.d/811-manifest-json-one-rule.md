- **Both verifier engines read the evidence manifest by one JSON rule** (#811). A BOM, UTF-16,
  `NaN`/`Infinity`, a number past the double range, a lone surrogate, nesting deeper than 127,
  `artifacts` that is not a list, or a `contract.digest` that is not a string is now exit 2 in
  both engines; the reference engine no longer passes some of them or exits 1 with a traceback.
