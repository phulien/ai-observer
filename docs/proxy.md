# The proxy

The proxy sits between the agents and their servers. It passes everything on and saves how big each call was. It sees Claude Code in the terminal and in the Claude desktop app, and Codex in the terminal and in the ChatGPT app. It does not see normal chats or Cowork.

## What `make start` changes

`make start` adds two entries to `~/.claude/settings.json`, and `make stop` removes them:

| Entry                 | Does                                                                                       |
|-----------------------|--------------------------------------------------------------------------------------------|
| `HTTPS_PROXY`         | Sends the traffic of Claude Code through the proxy                                         |
| `NODE_EXTRA_CA_CERTS` | Makes Claude Code trust the certificate of the proxy, so that the proxy can read the calls |

The certificate is made on your Mac and is valid only for `api.anthropic.com`. Only Claude Code and the Node programs that it runs trust it.

If you have Codex, `make start` also adds one line to `~/.codex/config.toml`, and `make stop` removes it:

| Setting           | Does                                    |
|-------------------|-----------------------------------------|
| `openai_base_url` | Makes Codex send its calls to the proxy |

Codex needs no certificate. Its calls are not encrypted on the way to the proxy, but that way never leaves your Mac. The proxy sends them on, encrypted, to `chatgpt.com` if you use a ChatGPT login, or to `api.openai.com` if you use an API key.

Sessions that are open do not change. Restart them, and the ChatGPT app, after `make start` and after `make stop`.

Programs that Claude runs, such as `git`, also use the proxy. The proxy passes their traffic on without reading it.

## If something does not work

If the proxy crashes, macOS starts it again. If an agent still cannot reach its server, run `make start`. If that does not help, run `make stop`, or delete the entries yourself. The proxy writes its problems to `proxy.log`, next to the [database](data.md).

A program that calls `api.anthropic.com` itself can refuse the certificate. Run that program with `env -u HTTPS_PROXY`.

If a file already names another network proxy or another `openai_base_url`, `make start` changes nothing and tells you.
