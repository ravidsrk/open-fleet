- **Both engines print the local-base NOTE of `floor` and `diff-scope` in one form** (#811).
  With `--base` naming a local branch, the Python reference quoted the name with Python's repr
  (`'main'`) and the native engine with Rust's Debug form (`"main"`), which also escape some
  names differently; both now print the name as a JSON string (`"main"`).
