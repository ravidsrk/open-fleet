- **The shipped certification record validates again after the id-only rewrite of `main`** (#811).
  `certification.py check` accepts an in-repo provider's `witnessed.upstream_version` when it is a
  commit that is an ancestor of HEAD, or else only when it is a commit object whose non-empty tree
  is the tree of a commit on HEAD's history. A tag or tree id, an unknown object, an empty tree or
  a tree HEAD's history never carried is still refused. The lane is in `certification.py` only;
  `run_report.py` and the other verifiers keep the ancestry rule.
