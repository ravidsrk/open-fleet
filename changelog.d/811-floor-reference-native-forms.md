- **The reference floor guard catches the ten forms only the native engine caught** (#811).
  CI runs the reference engine, which missed the upper-case and file-level `ruff:`/`flake8:`
  lint suppressions, inner and spaced Rust `allow`/`ignore` attributes, a comment-only `catch`,
  an `except` whose only statement is the no-op one on the next line, a lower-case stub return
  marker, and a deleted `assert_eq!`-style macro in a test path. It now uses the native
  engine's patterns under the same rule names and details.
