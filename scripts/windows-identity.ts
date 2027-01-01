const roles = ["runner", "a", "b"] as const;
type Identities = Record<(typeof roles)[number], Record<string, unknown>>;

export function identityProblems(identities: Identities): string[] {
  const problems: string[] = [];
  const sids = new Set<string>();
  for (const role of roles) {
    const { account, sid, integrity, elevated, administrator, temp } = identities?.[role] ?? {};
    if (typeof account !== "string" || !account.trim()) problems.push(`${role}: invalid account`);
    if (typeof temp !== "string" || !temp.trim()) problems.push(`${role}: invalid temp`);
    if (typeof sid !== "string" || !sid.trim()) problems.push(`${role}: invalid SID`);
    else if (sids.has(sid)) problems.push(`${role}: duplicate SID ${sid}`);
    else sids.add(sid);
    if (!Number.isInteger(integrity)) problems.push(`${role}: invalid integrity`);
    else if (role !== "runner" && integrity !== 8192) problems.push(`${role}: expected medium integrity (8192)`);
    if (typeof elevated !== "boolean") problems.push(`${role}: invalid elevated flag`);
    else if (elevated !== (role === "runner")) problems.push(`${role}: ${elevated ? "elevated" : "not elevated"}`);
    if (typeof administrator !== "boolean") problems.push(`${role}: invalid administrator flag`);
    else if (role !== "runner" && administrator) problems.push(`${role}: administrator`);
  }
  return problems;
}

const levels: Record<number, string> = { 0: "untrusted", 4096: "low", 8192: "medium", 8448: "medium plus", 12288: "high", 16384: "system", 20480: "protected" };
const flag = (value: unknown) => (typeof value !== "boolean" ? "invalid" : value ? "yes" : "no");

if (import.meta.main) {
  const identities: Identities = JSON.parse(await Bun.stdin.text());
  for (const role of roles) {
    const { account, sid, integrity, elevated, administrator, temp } = identities?.[role] ?? {};
    const level = typeof integrity === "number" ? levels[integrity] : undefined;
    console.log(
      `${role}: ${account} ${sid}, integrity ${level ?? "unknown"} (${integrity}), elevated ${flag(elevated)}, administrator ${flag(administrator)}, temp ${temp}`,
    );
  }
  const problems = identityProblems(identities);
  for (const problem of problems) console.error(problem);
  if (problems.length) process.exit(1);
}
