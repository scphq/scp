import { useEffect, useMemo, useState } from "react";
import { stateOf } from "../data/query";
import { useIndex, useStore } from "../data/store";
import type { Notification } from "../data/types";
import { setUi, toast } from "../ui/app-state";
import { IssueDetailView } from "../ui/detail";
import { I, StatusIcon } from "../ui/icons";
import { AgentAvatar, ago, Avatar, Kbd, now } from "../ui/kit";
import { registerList } from "../ui/list-registry";
import { navigate } from "../ui/router";
import { Bar } from "../ui/shell";
import { Empty } from "./issues";

const REASON: Record<Notification["reason"], string> = {
  assigned: "Assigned",
  owner: "Owner",
  agent: "Agent",
  subscribed: "Subscribed",
  mention: "Mention",
  ancestor: "Below yours",
  review: "Review",
  due: "Due",
};

export function Inbox() {
  const ix = useIndex();
  const store = useStore();
  const [filter, setFilter] = useState<"all" | "unread">("all");
  const list = useMemo(
    () =>
      ix.ws.notifications
        .filter((n) => !n.archivedAt && (!n.snoozedUntil || Date.parse(n.snoozedUntil) < now()) && (filter === "all" || !n.readAt))
        .sort((a, b) => b.at.localeCompare(a.at)),
    [ix, filter],
  );
  const [current, setCurrent] = useState<string | null>(list[0]?.id ?? null);
  const sel = list.find((n) => n.id === current) ?? list[0];
  const issue = sel ? ix.issue.get(sel.issueId) : undefined;

  useEffect(() => {
    if (sel && !sel.readAt) {
      const t = setTimeout(() => void store.mutate({ op: "inbox.mark", ids: [sel.id], read: true }), 600);
      return () => clearTimeout(t);
    }
  }, [sel, store]);
  useEffect(() => {
    if (issue) setUi({ focus: issue.id });
  }, [issue]);
  useEffect(
    () =>
      registerList({
        move(d) {
          const k = list.findIndex((n) => n.id === sel?.id);
          const next = list[Math.max(0, Math.min(list.length - 1, k + d))];
          if (next) {
            setCurrent(next.id);
            document.getElementById(`n-${next.id}`)?.scrollIntoView({ block: "nearest" });
          }
        },
        toggle() {},
        open() {
          if (issue) navigate(`/issue/${issue.key}`);
        },
        peek() {},
        ids: () => (issue ? [issue.id] : []),
      }),
    [list, sel, issue],
  );

  const archive = (n: Notification) => {
    void store.mutate({ op: "inbox.mark", ids: [n.id], archived: true });
    toast("Archived");
  };
  const snooze = (n: Notification) => {
    void store.mutate({ op: "inbox.mark", ids: [n.id], snoozeUntil: new Date(now() + 86_400_000).toISOString() });
    toast("Snoozed until tomorrow");
  };
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement;
      if (t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.isContentEditable || !sel || e.metaKey || e.ctrlKey) return;
      if (e.key === "Backspace" || e.key === "y") archive(sel);
      if (e.key === "h") snooze(sel);
      if (e.key === "u") void store.mutate({ op: "inbox.mark", ids: [sel.id], read: !sel.readAt });
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  return (
    <>
      <Bar crumbs={[{ label: "Inbox" }]} icon={<I.inbox size={15} />}>
        <span className="seg">
          <button type="button" aria-pressed={filter === "all"} onClick={() => setFilter("all")}>
            All
          </button>
          <button type="button" aria-pressed={filter === "unread"} onClick={() => setFilter("unread")}>
            Unread {ix.ws.unread > 0 && <span className="mono">{ix.ws.unread}</span>}
          </button>
        </span>
        <button type="button" className="btn small" onClick={() => void store.mutate({ op: "inbox.mark", ids: "all", read: true })}>
          Mark all read
        </button>
      </Bar>
      <div className="inbox">
        <div className="inbox-list" role="listbox" aria-label="Notifications">
          {list.length === 0 && <Empty title="Inbox zero">Updates on items you own, run or follow land here.</Empty>}
          {list.map((n) => {
            const actor = ix.actor.get(n.actorId);
            const it = ix.issue.get(n.issueId);
            return (
              <div
                key={n.id}
                id={`n-${n.id}`}
                className={`note-row${n.readAt ? " read" : ""}`}
                role="option"
                aria-selected={sel?.id === n.id}
                data-focus={sel?.id === n.id}
                onClick={() => setCurrent(n.id)}
              >
                {actor?.kind === "agent" ? <AgentAvatar actor={actor} lg /> : <Avatar actor={actor} lg />}
                <div className="t1">
                  {it && <StatusIcon state={stateOf(ix, it)} size={13} />}
                  <span className="mono" style={{ color: "var(--dim)", fontSize: 11, fontWeight: 400, flex: "none" }}>
                    {n.item.short_id}
                  </span>
                  <span>{n.item.title}</span>
                </div>
                <span className="when">
                  {n.readAt ? (
                    ago(n.at)
                  ) : (
                    <i className="unread-dot" style={{ display: "inline-block" }}>
                      <span className="sr">Unread</span>
                    </i>
                  )}
                </span>
                <div className="t2">
                  <span style={{ color: "var(--ink)" }}>{actor?.name}</span> {n.summary}
                  <span className="due" style={{ marginLeft: 6 }}>
                    {REASON[n.reason]}
                  </span>
                </div>
              </div>
            );
          })}
        </div>
        <div style={{ display: "flex", flexDirection: "column", minHeight: 0 }}>
          {sel && issue ? (
            <>
              <div className="toolbar" style={{ gap: 8 }}>
                <span className="due">{REASON[sel.reason]}</span>
                <span style={{ marginLeft: "auto", display: "inline-flex", gap: 6 }}>
                  <button type="button" className="chip" onClick={() => snooze(sel)}>
                    <I.snooze size={13} /> Snooze <Kbd keys={["H"]} />
                  </button>
                  <button type="button" className="chip" onClick={() => archive(sel)}>
                    <I.archive size={13} /> Archive <Kbd keys={["Y"]} />
                  </button>
                </span>
              </div>
              <IssueDetailView key={issue.id} issue={issue} mode="page" />
            </>
          ) : (
            <Empty title="Nothing selected" />
          )}
        </div>
      </div>
    </>
  );
}
