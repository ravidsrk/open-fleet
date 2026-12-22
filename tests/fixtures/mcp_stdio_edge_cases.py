"""AR-54 (#811): the stdio cases both MCP servers must answer alike (tests/test_product_cli_mcp_ui.py
runs them on the Python server, tests/fixtures/rust_product_oracle_suite.py on the native one)."""
import json

# AR-54 (#811): what a stdio MCP server must survive and how it must answer. A message that is not
# an object is an Invalid Request (-32600, id null), `null` is a message and not the end of input,
# a notification (no `id`) is never answered, and a JSON array is a batch answered by one array.
MCP_STDIO_EDGE_LINES = (
    "[1,2]",
    "123",
    "null",
    '{"jsonrpc":"2.0","method":"notifications/roots/list_changed"}',
    '{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":1,"progress":1}}',
    '{"jsonrpc":"2.0","method":"tools/list"}',
    '[{"jsonrpc":"2.0","id":20,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/x"},'
    '{"jsonrpc":"2.0","id":21,"method":"ping"}]',
    '[{"jsonrpc":"2.0","method":"notifications/x"}]',
    "[]",
    '{"jsonrpc":"2.0","id":30,"method":"ping"}',
)


def check_mcp_stdio_edge_answers(case, proc):
    """The answers `MCP_STDIO_EDGE_LINES` must get, in order, from either engine's server."""
    case.assertEqual(proc.returncode, 0, proc.stderr)
    case.assertNotIn("Traceback", proc.stderr)
    answers = [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]
    invalid = {"jsonrpc": "2.0", "id": None, "error": {"code": -32600}}

    def is_invalid(answer):
        return (isinstance(answer, dict) and answer.get("id", "absent") is None
                and answer.get("error", {}).get("code") == -32600)

    case.assertEqual(len(answers), 6, answers)  # notifications and an all-notification batch: none
    case.assertIsInstance(answers[0], list, "a batch of two non-objects gets an array of two errors")
    case.assertEqual(len(answers[0]), 2)
    case.assertTrue(all(is_invalid(a) for a in answers[0]), answers[0])
    case.assertTrue(is_invalid(answers[1]), (invalid, answers[1]))
    case.assertTrue(is_invalid(answers[2]), (invalid, answers[2]))
    case.assertEqual(answers[3], [{"jsonrpc": "2.0", "id": 20, "result": {}},
                                  {"jsonrpc": "2.0", "id": 21, "result": {}}])
    case.assertTrue(is_invalid(answers[4]), ("an empty batch", answers[4]))
    case.assertEqual(answers[5], {"jsonrpc": "2.0", "id": 30, "result": {}})
