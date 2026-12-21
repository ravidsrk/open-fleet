- **Under a coordinator oracle scope, a `.txt` manifest beside the test is production code**
  (#811). The oracle-scope check asked only whether a changed path wore a prose suffix, so a
  characterization or documentation unit that also rewrote `requirements.txt`, `constraints.txt`,
  `CMakeLists.txt` or a root `notes.txt` rode the coordinator's exception and was graded
  `verify: OK`, in both engines. The report-prose rule of the report-only check now decides what
  is code there too (`.txt` is prose only under `docs/`, never a dependency or build manifest), and
  the existing refusal names it. Behaviour change: an honest characterization unit that adds a test
  dependency to a requirements file is now refused and must be split into its own unit.
