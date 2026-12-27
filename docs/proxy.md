# The proxy

The proxy sits between Claude Code and Anthropic's server. It passes everything on and saves how big each call was. It sees Claude Code in the terminal and in the Claude desktop app, but not normal chats or Cowork.

## What `make start` changes

`make start` adds two entries to `~/.claude/settings.json`, and `make stop` removes them:

| Entry                 | Does                                                                                       |
|-----------------------|--------------------------------------------------------------------------------------------|
| `HTTPS_PROXY`         | Sends the traffic of Claude Code through the proxy                                         |
| `NODE_EXTRA_CA_CERTS` | Makes Claude Code trust the certificate of the proxy, so that the proxy can read the calls |

The certificate is made on your Mac and is valid only for `api.anthropic.com`. Only Claude Code and the Node programs that it runs trust it.

Sessions that are open do not change. Restart them after `make start` and after `make stop`.

Programs that Claude runs, such as `git`, also use the proxy. The proxy passes their traffic on without reading it.

## If something does not work

If the proxy crashes, macOS starts it again. If Claude Code still cannot reach its server, run `make start`. If that does not help, run `make stop`, or delete the two entries yourself. The proxy writes its problems to `proxy.log`, next to the [database](data.md).

A program that calls `api.anthropic.com` itself can refuse the certificate. Run that program with `env -u HTTPS_PROXY`.

If the file already names another network proxy, `make start` does not change it and tells you.
