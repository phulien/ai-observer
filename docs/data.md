# Your data

Everything stays on your Mac, in `~/Library/Application Support/token-recount`:

| File                                 | Holds                                                                    |
|--------------------------------------|--------------------------------------------------------------------------|
| `numbers.db`                         | The numbers of each call, with session IDs and folder names              |
| `proxy.log`                          | Problems of the proxy, with the names of servers that it could not reach |
| `check.log`                          | The result of the last daily check                                       |
| `certificate.pem`, `certificate.key` | The certificate of the proxy, and its key                                |
| `token-recount`, `popup.app`         | The installed programs                                                   |

token-recount never saves your login, your prompts or Claude's replies. It also does not save the calls that Claude Code makes while token-recount is off. Only your user account can read the database.

A [reset](popup.md#what-counts) deletes no calls. The older ones stay in the database, but they do not count any more.

The proxy accepts connections only from your Mac. It reads only the traffic to `api.anthropic.com`, and sends that traffic only there.

To remove token-recount, run `make stop`. Then delete this folder and the three `token-recount` files in `~/Library/LaunchAgents`.
