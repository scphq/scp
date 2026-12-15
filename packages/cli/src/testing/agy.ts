export const SPAWN_RULES = [
  "mcp(scp/relay_*)",
  "mcp(*/relay_spawn)",
  "mcp(*/*)",
  "mcp(scp)",
  "mcp(s?p/rel*y_s?aw*)",
  "mcp(*cp/relay_s*)",
  " \tMCP(ScP/RELAY_SPAWN) ",
  "mcp(scp/relay_spawn)",
  "mcp(scp/*)",
  "mcp(*)",
]

export const OTHER_RULES = ["mcp(other/*)", "mcp(*/relay_sen?)", "mcp(sc?/relay_spaw)", "mcp(scp/relay.spawn)", "command(swarm)"]

export const BLANK = { empty: "", whitespace: "\t \u00a0", unicodeSpace: "\u00a0\ufeff" }

export const ORIGINALS = {
  multiline: " \t\r\n  \n",
  noNewline: '{"trustedWorkspaces":[]}',
  deny: ' { "permissions" : { "deny": ["command(x)"] } }  \r\n',
  nullPermissions: '{"permissions":null}',
  nullAllow: '{"permissions": {"allow": null}}',
  tabs: ' {\r\n\t"permissions": {"allow": null}\r\n}\r\n',
  crlf: '{\r\n\t"permissions": { "allow" : [ \r\n ] }\r\n}\r\n',
  escaped: '{"z":1e+9,"3":9,"permissions":{"all\\u006fw" : [ "x,]}", {"a":[1,2]}, "\\ud83d\\ude00", "\\\\ud800" ]},"a":-0}',
  escapedAllow: '{"permissions":{"all\\u006fw" : [ "x,]}", {"a":[1,2]}, "\\ud83d\\ude00", "\\\\ud800" ]},"a":-0}',
  nested: '{"other":{"permissions":{},"allow":1,"allow":2},"permiss\\u0069ons":{"allow":[{"a:b":["雪", "🍂"]}],"deny":[]}}',
}

const settings = '{"permissions":{"allow":["mcp(scp/relay_spawn)"]}}'
export const UNREADABLE = {
  surrogate: Buffer.from(`{"note":"\\ud83d",${settings.slice(1)}`),
  bom: Buffer.from(`\ufeff${settings}`),
  comment: Buffer.from(`// comment\n${settings}`),
  bytes: Buffer.concat([Buffer.from('{"note":"'), Buffer.from([255]), Buffer.from(`",${settings.slice(1)}`)]),
  truncated: Buffer.from(settings.slice(0, -1)),
  repeatedPermissions: Buffer.from('{"permissions":{"allow":["mcp(*)"]},"permiss\\u0069ons":{"allow":[]}}'),
  repeatedAllow: Buffer.from('{"permissions":{"all\\u006fw":["mcp(*)"],"allow":[]}}'),
}
