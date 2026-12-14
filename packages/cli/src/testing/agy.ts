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

const settings = '{"permissions":{"allow":["mcp(scp/relay_spawn)"]}}'
export const UNREADABLE = {
  surrogate: Buffer.from(`{"note":"\\ud83d",${settings.slice(1)}`),
  bom: Buffer.from(`\ufeff${settings}`),
  comment: Buffer.from(`// comment\n${settings}`),
  bytes: Buffer.concat([Buffer.from('{"note":"'), Buffer.from([255]), Buffer.from(`",${settings.slice(1)}`)]),
  truncated: Buffer.from(settings.slice(0, -1)),
  empty: Buffer.from(""),
}
