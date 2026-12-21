- **A cancelled or connection-lost ask keeps its resume id** (#811). When `orchestration ask`
  returns a null answer without timing out but names its `messageId`, `hitl_ask.py` now prints
  `HITL_ASK_TIMEOUT=no HITL_RESUME=<id>`, the reason and the rerun command on stderr before its
  `FAILED` line, so the question is resumed rather than lost or asked again. Exit codes are
  unchanged, a receipt with no id prints `FAILED` alone, and no answer is ever printed for it.
