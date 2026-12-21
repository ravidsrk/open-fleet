- **The floor's `assertion-removed` rule sees JUnit, Go, pytest-helper, mock and Rust unit-test assertions** (#811).
  Deleting `assertEquals(...)`, `t.Fatalf(...)`, `require.Equal(...)`, `with pytest.raises(...)`,
  `m.assert_called_once()` from a test, or an `assert_eq!` from a `#[cfg(test)]` module of a
  surviving `.rs` source file, was clean in both engines. Both now flag it; a macro removed above
  the base blob's first `#[cfg(test)]` line stays production code and is not this rule.
