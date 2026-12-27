# token-recount

token-recount is an always-on Mac app that tracks the tokens that Claude Code and Codex use: input, cached input and output. It covers both in the terminal and in the Claude and ChatGPT desktop apps, but not normal chats.

<img src="docs/popup.png" width="310" alt="A small window with bars for today's input, cached and output tokens">

## Why

Anthropic and OpenAI are the only sources of your token numbers. You cannot check them, and a silent change in the counting is hard to notice. token-recount keeps its own record on your Mac.

## What it helps with

- See how much you use, by session, day, week or month, and by agent or model.
- Compare the server's numbers with the agent's log and with an independent count of the text.
- Get a warning when the same text starts to cost more or fewer tokens.
- See where today is likely to end.

## Set up

You need macOS 15 or later, Rust (with [asdf](https://asdf-vm.com), `make setup` installs it) and Apple's command line tools (`xcode-select --install`).

```bash
make start
```

This starts the app now and at every login. Then restart your open Claude Code sessions, Codex sessions and the ChatGPT app, so that token-recount sees their calls. After you update token-recount, run `make start` again.

To turn it off, always run `make stop`. Both agents send their calls through token-recount, so they cannot reach their servers if token-recount stops in another way. After `make stop`, restart them again.

Only calls from `make start` to `make stop` count. What the agents do while token-recount is off never counts.

## Use

Click the popup to see it clearly. Then click the name for another agent or model, or the period for the session, week or month. Click a bar to open its chart over time. The arrow in the top right corner sets all numbers to zero. Hold the mouse over a part to read what it means.

For more detail, run a [report](docs/reports.md), such as `make week`, `make sessions` or `make compare`.

## Architecture

```text
Claude Code, ──────> proxy ───────> servers of Anthropic
Codex                  │            and OpenAI
     │                 │                    ^
     │ its own         │ size of            │ the same texts,
     │ log             │ each call          │ once a day
     v                 v                    │
┌──────────────────────────┐                │
│         database         │ <──────── daily check
└──────────────────────────┘
     │                 │
     v                 v
   popup            reports
```

| Part                               | Does                                                                                           |
|------------------------------------|------------------------------------------------------------------------------------------------|
| [Popup](docs/popup.md)             | Shows the numbers and the warnings                                                             |
| [Proxy](docs/proxy.md)             | Passes the calls on, and saves the server's numbers next to its own count                      |
| [Daily check](docs/daily-check.md) | Notices when the counting changes. It uses about 11,000 tokens a day for each agent            |
| [Reports](docs/reports.md)         | Show the details in the terminal                                                               |
| [Database](docs/data.md)           | Holds numbers, session IDs and folder names, but never your login, your prompts or the replies |

To change the code, read [Development](docs/development.md).

## Credits

The independent count uses the word pieces and rules of [ctok](https://github.com/sanderland/ctok) by Sander Land, under the [MIT License](src/ctok/LICENSE). For Codex, it uses the [bpe-openai](https://github.com/github/rust-gems) crate by GitHub, also under the MIT License.

## License

[MIT](LICENSE)
