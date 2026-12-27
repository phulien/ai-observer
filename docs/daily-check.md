# The daily check

Once a day, token-recount sends the same three texts to Haiku, Sonnet and Opus, and to the model that is set in Codex. The texts are English, Vietnamese and code. It saves how many tokens each text costs. The texts never change, so a new number means that the counting changed.

If a number moves by more than 1%, the popup and every report show a warning for 7 days. `make rates` shows the history.

## When it runs

The check runs when you log in, and at 10:00, 14:00 and 18:00. After it succeeds, it does nothing for the rest of the day. To run it now, use `make check`.

It uses about 11,000 tokens of your Claude plan a day, and about as many of your ChatGPT plan. The popup and the reports do not include them.

## If a day is missing

A check that fails saves nothing, so it can run again on the same day. If only Codex fails, the result of Claude still counts, and the other way around. To see why it failed, read `check.log`, next to the [database](data.md).

The check looks for Claude Code and Codex in `~/.local/bin` and `/opt/homebrew/bin`, and then in the Claude and ChatGPT desktop apps. It runs for whichever of the two agents are available.
