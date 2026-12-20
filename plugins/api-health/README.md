# Headless developer example

Copy `developer.toml` to a new project's `bridle.toml`, with this `api-health` directory beside the project directory. The example assumes an existing API serving `GET http://127.0.0.1:8080/health`. To use another port, edit the plugin manifest before reviewing and approving its bundle. The plugin starts no listener. It uses isolated-mode Python 3, a two-second socket timeout, no proxies and no redirects. Only HTTP 200 counts as success.

Materialize the local plugin and approve its exact bundle through the trusted host before use. `process.spawn` and `net.outbound` are required **up front**. This is an unsandboxed stdio plugin: the loopback restriction is implemented in the reviewed code, not an OS network sandbox.

Use `bridleos --headless` and invoke `command.run` with the mounted `path`, `command: "api.health"` and `args: {}` over the local daemon socket. Repeat after restart. Attach `tui-chat` to the same project and use `/reflect` to review the [local suggestion](../learning-local/README.md). `/deny` keeps the current setup; `/apply` adds a palette shortcut, not a scheduled probe or a grant.
