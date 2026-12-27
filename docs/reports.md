# The reports

The popup shows the main numbers. For more detail, run a report in the folder of token-recount:

| Command                                  | Shows                                                                      |
|------------------------------------------|----------------------------------------------------------------------------|
| `make week`, `make month`                | This week or month, by model                                               |
| `make days`, `make weeks`, `make months` | One line for each day, week or month                                       |
| `make sessions`                          | The largest sessions                                                       |
| `make calls`                             | The latest calls                                                           |
| `make compare`                           | The server's numbers, the log and our own count, side by side              |
| `make rates`                             | Characters per token, and the history of the [daily check](daily-check.md) |
| `make predict`                           | Where today is likely to end                                               |

To see more lines in a list, add `n`, as in `make days n=30`.

Days follow the time zone of your Mac, and weeks start on Monday. The column `verified` counts the calls that the proxy saw. The numbers of the other calls come from the agent's own log.

The reports count the same calls as the popup: only those from `make start` to `make stop`, and only since the last [reset](popup.md#what-counts).

## `make compare`

Some calls send the whole conversation (`all`). Others send only what is `new`, and then both counts show only that part. A `?` means that the proxy did not see the call before it, or that the reply to that call was cut off. It can also mean that Codex compressed the request. Codex does this only if it cannot open a WebSocket.

OpenAI's tokenizer is public, so our own count for Codex is exact for plain text. Claude's tokenizer is not public, so its count uses the pieces and rules of [ctok](https://github.com/sanderland/ctok), an unofficial copy of it. The server counts more, because it adds hidden tokens around each message and tool call. This matters most in small calls. For Codex, it is 6 tokens for each message. A Codex call with the whole conversation can also cost less than our count, probably because the server writes the list of tools in a shorter form.

The last column compares the log with the server: `same`, `differs` or `missing`. Claude Code does not log every call. The column also marks a reply that was cut off, because the server's number for it is too low. For Codex, that number is 0, because its server reports the usage only at the end.

## `make rates`

The first table shows how many characters one token stands for, by day and model. The characters are our own exact count. A lower number means that the same text costs more tokens.

This number also depends on the text. Code, English and other languages differ, and images cost tokens without adding text. Only the second table, from the daily check, shows that the counting itself changed.

## `make predict`

The report starts with what you used today. It adds the least and the most that you used in the rest of the day in the last 14 days. It also shows how often that range was right in the last 30 days. In the morning, it is right less often.

A prediction needs 14 days in a row with token-recount on.
