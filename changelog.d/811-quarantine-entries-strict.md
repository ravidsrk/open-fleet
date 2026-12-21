- **A malformed quarantine entry now fails the gates instead of blocking nothing** (#811).
  `runtime/quarantine.json` matched names exactly, so a wrong case, a stray space or a duplicated
  key left an entry silently inert while every gate said clean. Both engines now refuse a
  component name that is not the canonical lower-case kebab-case spelling and a key repeated in
  any object (exit 3, cannot evaluate), and `scripts/validate.py` fails an entry that names no
  mission, playbook or pinned pack in the catalog. Target repos and bundles, which hold a partial
  catalog, are not failed for an unknown name. The deny-list itself is unchanged.
