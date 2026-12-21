- **The floor knows more ways to skip a test** (#811).
  The bare imported unittest decorators, a pytest mark imported on its own, an import-or-skip
  call, conftest's collection deny-lists, and a deselect or ignore option in a pytest config
  file (`pytest.ini`, `pyproject.toml`, `setup.cfg`, `tox.ini`) were clean in both engines. Both
  now report them as `test-made-easier`.
