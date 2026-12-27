# Development

| Command      | Does                                            |
|--------------|-------------------------------------------------|
| `make setup` | Installs Rust with asdf                         |
| `make build` | Builds the program                              |
| `make test`  | Runs the tests                                  |
| `make lint`  | Checks the format and looks for common mistakes |
| `make clean` | Deletes the build files, but not your data      |

To install your changes, run `make start`. This restarts the proxy, so replies that are on their way are cut off.

## How the parts work together

There is one Rust program, `token-recount`, with a command for each part. The parts share only the database:

1. `token-recount serve` is the proxy. For each call, it saves the usage that the server reports and its own count of the text.
2. `token-recount watch` reads new lines in the logs of Claude Code and Codex once a second, and looks for new logs every ten seconds. It prints the numbers for the popup as JSON, and the popup only draws them.
3. `token-recount check` is the daily check. It runs Claude Code and Codex with a proxy of their own, so these calls are not counted as yours.
4. The reports read new lines in the logs, and then print a table.

A call has the same message ID in the log and in the proxy, so each call counts once. Codex calls it the response ID, and it starts with `resp`. The server's numbers come first. The log fills in the calls that the proxy did not see, and the names of sessions and folders.

The table `runs` holds the times when token-recount was on, and only calls from those times count. `make start` runs `token-recount connect`, which starts a new time unless one is open. `make stop` runs `token-recount disconnect`, which ends it. The arrow on the popup runs `token-recount reset`, which deletes the older times and starts the open one again.

## Files

| File                                        | Does                                                                                    |
|---------------------------------------------|-----------------------------------------------------------------------------------------|
| `src/main.rs`                               | Reads the command line                                                                  |
| `src/proxy.rs`                              | Passes the traffic on                                                                   |
| `src/websocket.rs`                          | Reads the messages of Codex, which sends all its calls through one WebSocket            |
| `src/measure.rs`                            | Counts the text, and reads the usage that the server reports                            |
| `src/tokens.rs`, `src/ctok/`                | Count tokens without the server                                                         |
| `src/store.rs`                              | Holds the database, and reads the logs                                                  |
| `src/reports.rs`                            | Makes the reports, the prediction and the warnings                                      |
| `src/watch.rs`                              | Adds up the numbers for the popup                                                       |
| `src/check.rs`, `src/texts/`                | Run the daily check. Do not edit the texts, because their history is then worth nothing |
| `src/settings.rs`, `certificate.cnf`        | Send Claude Code through the proxy, with a certificate, and Codex without one           |
| `popup.swift`, `Info.plist`                 | Draw the popup                                                                          |
| `proxy.plist`, `popup.plist`, `daily.plist` | Tell macOS what to run                                                                  |
