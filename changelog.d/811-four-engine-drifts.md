- **Four small differences between the engines are gone** (#811). `decisions check --since`
  with a date that is not a calendar date is exit 2 in both; the verifier refuses an abbreviated
  option such as `--manif` in both; `route --json` for a query with no scoring tokens carries the
  same keys natively; and a file named `..py` has the suffix `.py` in both diff-scope engines.
