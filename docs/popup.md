# The popup

The popup floats above your other windows and never takes the keyboard.

<img src="popup.png" width="310" alt="A small window with bars for today's input, cached and output tokens">

## Use it

- Click the popup to see it clearly. It is see-through until then, and again when the mouse leaves.
- After that click, click the name for another agent or model, or the period for another period.
- Also after that click, click a bar or the characters per token to open its [chart](#charts). Click it again to close the chart.
- Also after that click, click the arrow in the top right corner to [set all numbers to zero](#what-counts).
- Also after that click, hold the mouse over a part to read what it means and the exact number.
- Drag it to another place.
- Click the gauge icon in the menu bar to hide it or to show it again.
- Right-click it to hide or close it. If you close it, it opens again at the next login, or when you run `make start`.

## What it shows

| Part                 | Meaning                                                                                                         |
|----------------------|-----------------------------------------------------------------------------------------------------------------|
| Face                 | Awake while an agent works, and worried if there is a warning                                                   |
| Verified             | The share of the calls that the proxy saw. "log only" means that the numbers come only from the agent's own log |
| Input                | New text that was sent, also from files and tools                                                               |
| Cached               | Earlier text that the model read again. Each call reads the whole conversation, so this number grows fast       |
| Output               | The replies. The lighter part is thinking                                                                       |
| Characters per token | How much text one token stands for, in the new text (`in`) and in the replies (`out`)                           |
| Last call            | The new input and the output of the last call                                                                   |

`All models` holds Claude Code and Codex together. If you use both, there is also a sum for `Claude` and for `Codex`.

The numbers are tokens. `k` is a thousand and `M` is a million. A full bar is your busiest session or day in 30 days, your busiest week in 90 days, or your busiest month in a year.

For today and all models, the text over the Input and Output bars also shows where the day is likely to end. This needs 14 days in a row with token-recount on. A stop or a reset starts these 14 days again.

## Charts

The chart of a bar shows the same tokens over time, for the model and the period that you chose. The columns add up to the number next to the bar:

| Period      | One column is                                          |
|-------------|--------------------------------------------------------|
| Session     | An hour, or a day if the session is longer than 2 days |
| Today       | An hour                                                |
| Week, Month | A day                                                  |

The chart of the characters per token always shows days, up to the last 30. An orange line marks a day when the [daily check](daily-check.md) found that the same text costs more or fewer tokens. Without an orange line, a change usually means that the text was different, such as more code.

Hold the mouse over a column or a day to read the exact numbers. If the chart does not fit on the screen, the popup moves up until you close the chart.

## What counts

The popup and the [reports](reports.md) count only the calls from `make start` to `make stop`. If you restart your Mac or update token-recount with `make start`, it counts on.

The arrow in the top right corner resets the popup and the reports. All numbers go to zero and count only from that moment, as after the first `make start`. The older calls stay in the [database](data.md), but they do not count any more.

## Warnings

With a warning, the face is worried and the popup is easier to see. Hold the mouse over the face to read the reason:

- The proxy is not running.
- The same text costs more or fewer tokens than before.
- The log and the server had different numbers for a call in the last hour.
- A reply was cut off in the last hour. The server reports too few tokens for it, and none for Codex.
- Some lines in a log could not be read, so the totals can be too low.
- The program that sends the numbers to the popup stopped. The popup starts it again.
