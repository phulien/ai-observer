# The daily check

Once a day, token-recount sends the same three texts to Haiku, Sonnet and Opus. The texts are English, Vietnamese and code. It saves how many tokens each text costs. The texts never change, so a new number means that the counting changed.

If a number moves by more than 1%, the popup and every report show a warning for 7 days. `make rates` shows the history.

## When it runs

The check runs when you log in, and at 10:00, 14:00 and 18:00. After it succeeds, it does nothing for the rest of the day. To run it now, use `make check`.

It uses about 11,000 tokens of your Claude plan a day. The popup and the reports do not include them.

## If a day is missing

A check that fails saves nothing, so it can run again on the same day. To see why it failed, read `check.log`, next to the [database](data.md).

The check looks for Claude Code in `~/.local/bin`, and then in the Claude desktop app.
