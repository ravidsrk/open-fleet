- **Both MCP servers survive malformed input, stay silent on notifications and answer batches**
  (#811). One stdin line `[1,2]` or `123` ended the Python server with a traceback, and `null`
  ended it silently, so the client lost every tool; both servers answered notifications (which
  JSON-RPC forbids) and neither handled a JSON-RPC batch. Now a message that is not an object
  gets `-32600 Invalid Request` and the server keeps serving, a message without an `id` is never
  answered, a JSON array is a batch answered by one array (an empty one is `-32600`), and the
  Python server also caps a `Content-Length` frame at 16 MiB as the native one does.
