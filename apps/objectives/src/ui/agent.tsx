import { useEffect, useRef, useState } from "react";
import { useChatMessages, useDecisionContext, useDetail, useIndex, useStore } from "../data/store";
import type { Actor, Comment, Issue, Wakeable } from "../data/types";
import { setUi, toast, useUi } from "./app-state";
import { I } from "./icons";
import { AgentAvatar, ago, Avatar, Kbd, Markdown, MOD, presenceLabel, trapTab } from "./kit";

const WAKE: Record<Wakeable, string> = { awake: "Awake", waking: "Waking", sleeping: "Sleeping", unwakeable: "Can't wake" };

export function WakeBadge({ state }: { state: Wakeable }) {
  return (
    <span className={`wake wake-${state}`} title={state === "unwakeable" ? "Retired, or its machine is gone: start a fresh lane from this issue" : undefined}>
      <i aria-hidden="true" />
      {WAKE[state]}
    </span>
  );
}

/** the wake target: who would pick this up, whether it can, and the two ways to talk to it */
export function AgentBar({ issue }: { issue: Issue }) {
  const ix = useIndex();
  const store = useStore();
  const ctx = useDecisionContext(issue.id);
  const a = ctx?.agent;
  const actor: Actor | undefined = a ? ix.actor.get(a.id) : undefined;
  const [busy, setBusy] = useState(false);
  const wake = async (fresh = false) => {
    setBusy(true);
    try {
      const d = await store.mutate({ op: "agent.wake", issueId: issue.id, ...(fresh ? { fresh: true } : {}) });
      toast(
        d.wake === "live"
          ? `${actor?.name} is awake and has the message`
          : d.wake === "waking"
            ? `Waking ${actor?.name}`
            : d.wake === "queued"
              ? `Queued for ${actor?.name}: it reads it when it is back`
              : d.wake === "fresh"
                ? "A fresh lane was requested from this issue"
                : "Held back: woken too recently",
      );
    } catch (e) {
      toast(e instanceof Error ? e.message : "The wake did not go out.");
    } finally {
      setBusy(false);
    }
  };
  const side = async () => {
    const open = ctx?.chats.find((c) => c.startedBy === ix.ws.me && c.state !== "ended" && c.state !== "failed");
    if (open) {
      setUi({ chat: { issueId: issue.id, chatId: open.id } });
      return;
    }
    try {
      const chat = await store.source.chatStart(issue.id);
      setUi({ chat: { issueId: issue.id, chatId: chat.id } });
      void store.loadContext(issue.id);
    } catch (e) {
      toast(e instanceof Error ? e.message : "The side chat did not start.");
    }
  };
  if (!ctx) return <div className="agent-bar loading-bar" aria-busy="true" />;
  if (!a)
    return (
      <div className="agent-bar">
        <AgentAvatar actor={undefined} lg />
        <span className="who">
          <b>No agent</b>
          <small>Nobody has worked on this yet</small>
        </span>
        {ix.caps.has("objectives.wake") && (
          <button type="button" className="btn small" disabled={busy} onClick={() => void wake(true)}>
            Start a lane from this issue
          </button>
        )}
      </div>
    );
  return (
    <div className="agent-bar">
      <AgentAvatar actor={actor} lg />
      <span className="who">
        <b>
          {actor?.name ?? "agent"} <WakeBadge state={a.wakeable} />
        </b>
        <small>{actor ? presenceLabel(actor) : ""}</small>
      </span>
      <span className="acts">
        {ix.caps.has("objectives.wake") && a.wakeable === "sleeping" && (
          <button type="button" className="btn small" disabled={busy} onClick={() => void wake()}>
            <I.bell size={12} /> Wake
          </button>
        )}
        {ix.caps.has("objectives.wake") && a.wakeable === "unwakeable" && (
          <button type="button" className="btn small" disabled={busy} onClick={() => void wake(true)}>
            <I.plus size={12} /> Start a fresh lane from this issue
          </button>
        )}
        {ix.caps.has("objectives.chat") && (
          <button
            type="button"
            className="btn small"
            onClick={() => void side()}
            title="A fork of the agent's session as it was; the live agent is not touched"
          >
            <I.comment size={12} /> Side chat
          </button>
        )}
      </span>
      {ix.caps.has("objectives.ask") && a.wakeable !== "unwakeable" && <AskBox key={issue.id} issue={issue} agent={actor} />}
    </div>
  );
}

/** a quick question to the live agent; the answer lands inline and in the activity */
export function AskBox({ issue, agent }: { issue: Issue; agent: Actor | undefined }) {
  const store = useStore();
  const d = useDetail(issue.id);
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const asks = (d?.comments ?? []).filter((c) => c.kind === "ask").slice(-2);
  const answerOf = (a: Comment) => d?.comments.find((c) => c.kind === "answer" && c.replyTo === a.id);
  const send = async () => {
    if (!text.trim() || sending) return;
    setSending(true);
    try {
      await store.mutate({ op: "agent.ask", issueId: issue.id, text: text.trim() });
      setText("");
    } catch (e) {
      toast(e instanceof Error ? e.message : "The question did not go out. Your text is kept.");
    } finally {
      setSending(false);
    }
  };
  return (
    <div className="ask">
      {asks.map((a) => {
        const ans = answerOf(a);
        return (
          <div className="ask-pair" key={a.id}>
            <div className="ask-q">
              <span className="k">You asked</span> {a.body}
            </div>
            <div className={`ask-a${ans ? "" : a.pending === false ? " failed" : " pending"}`}>
              <span className="k">{agent?.name ?? "agent"}</span>{" "}
              {ans ? (
                ans.body
              ) : a.pending === false ? (
                <span className="bad">Not delivered{a.error ? `: ${a.error.message}` : ""}</span>
              ) : (
                <span className="dots">answering</span>
              )}
            </div>
          </div>
        );
      })}
      <div className="ask-input">
        <input
          value={text}
          onChange={(e) => setText(e.target.value)}
          placeholder={`Ask ${agent?.name ?? "the agent"} something quick...`}
          aria-label="Ask the live agent"
          onKeyDown={(e) => {
            e.stopPropagation();
            if (e.key === "Enter") {
              e.preventDefault();
              void send();
            }
          }}
        />
        <button type="button" className="btn small" disabled={!text.trim() || sending} onClick={() => void send()}>
          Ask
        </button>
      </div>
    </div>
  );
}

/** the side chat drawer: a fork of the agent's session, read-only toward the live one */
export function SideChat() {
  const open = useUi((s) => s.chat);
  if (!open) return null;
  return <SideChatBody key={open.chatId} issueId={open.issueId} chatId={open.chatId} />;
}

function SideChatBody({ issueId, chatId }: { issueId: string; chatId: string }) {
  const ix = useIndex();
  const store = useStore();
  const ctx = useDecisionContext(issueId);
  const messages = useChatMessages(chatId);
  const issue = ix.issue.get(issueId);
  const chat = ctx?.chats.find((c) => c.id === chatId);
  const agent = ctx?.agent ? ix.actor.get(ctx.agent.id) : undefined;
  const me = ix.actor.get(ix.ws.me);
  const [text, setText] = useState("");
  const [outcome, setOutcome] = useState<string | null>(null);
  const [kind, setKind] = useState<"decision" | "comment">("decision");
  const list = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const outcomeRef = useRef<HTMLTextAreaElement>(null);
  const writing = outcome !== null;
  const opener = useRef<HTMLElement | null>(typeof document === "undefined" ? null : (document.activeElement as HTMLElement | null));
  useEffect(() => {
    const prev = opener.current;
    return () => prev?.focus?.();
  }, []);
  useEffect(() => {
    (writing ? outcomeRef : input).current?.focus();
  }, [writing]);
  const waiting = messages.length > 0 && messages.at(-1)!.from === "human";
  useEffect(() => {
    list.current?.scrollTo({ top: list.current.scrollHeight });
  }, [messages.length]);
  const close = () => setUi({ chat: null });
  const send = async () => {
    const t = text.trim();
    if (!t) return;
    setText("");
    try {
      await store.source.chatSend(chatId, t);
    } catch (e) {
      setText(t);
      toast(e instanceof Error ? e.message : "Not sent.");
    }
  };
  const end = async (post: boolean) => {
    try {
      await store.source.chatEnd(chatId, post && outcome?.trim() ? { kind, text: outcome.trim() } : undefined);
      toast(post ? (kind === "decision" ? "Decision posted on the issue" : "Posted on the issue") : "Side chat ended");
      void store.loadDetail(issueId);
      void store.loadContext(issueId);
      close();
    } catch (e) {
      toast(e instanceof Error ? e.message : "The chat did not end.");
    }
  };
  if (!issue) return null;
  const lastReply = [...messages].reverse().find((m) => m.from === "chat");
  return (
    <>
      <div className="scrim" onMouseDown={close} />
      <aside className="drawer" role="dialog" aria-modal="true" aria-label={`Side chat on ${issue.key}`} onKeyDown={(e) => trapTab(e)}>
        <header className="drawer-head">
          <div>
            <div className="drawer-title">
              <I.comment size={14} /> Side chat <span className="mono dim">{issue.key}</span>
            </div>
            <div className="drawer-sub">
              {chat?.mode === "seeded" ? "Seeded from" : "A fork of"} {agent?.name ?? "the agent"}'s session as it was. The live agent is not touched.
            </div>
          </div>
          <button type="button" className="icon-btn" aria-label="Close side chat" onClick={close}>
            <I.close size={14} />
          </button>
        </header>
        <div className="drawer-meta">
          <span className="chip" style={{ height: 22 }}>
            {chat?.state === "failed"
              ? `failed${chat.reason ? `: ${chat.reason}` : ""}`
              : chat?.state === "starting" && messages.length === 0
                ? "starting"
                : chat?.mode === "seeded"
                  ? "seeded session"
                  : "forked session"}
          </span>
          {chat?.harness && <span className="due">{chat.harness}</span>}
          {chat?.machine && <span className="due">on {chat.machine}</span>}
          {chat?.endpoint && <span className="due">{chat.endpoint}</span>}
        </div>
        <div className="chat-list" ref={list} aria-live="polite">
          {messages.length === 0 && (
            <div className="due" style={{ padding: 16 }}>
              Starting the fork...
            </div>
          )}
          {messages.map((m) => (
            <div key={m.seq} className={`msg ${m.from}`}>
              <div className="msg-head">
                {m.from === "human" ? <Avatar actor={me} /> : <AgentAvatar actor={agent} />}
                <b>{m.from === "human" ? "You" : `${agent?.name ?? "agent"} (fork)`}</b>
                <span className="t">{ago(m.at)}</span>
              </div>
              <div className="msg-body">
                <Markdown text={m.text} />
              </div>
            </div>
          ))}
          {waiting && (
            <div className="msg pending">
              <div className="msg-head">
                <AgentAvatar actor={agent} />
                <span className="dots">thinking</span>
              </div>
            </div>
          )}
        </div>
        {outcome === null ? (
          <div className="composer" style={{ margin: 12 }} key="compose">
            <textarea
              ref={input}
              placeholder="Ask the fork anything. Enter sends, Shift+Enter breaks the line."
              value={text}
              onChange={(e) => setText(e.target.value)}
              aria-label="Message the side chat"
              onKeyDown={(e) => {
                e.stopPropagation();
                if (e.key === "Escape") close();
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  void send();
                }
              }}
            />
            <div className="composer-foot">
              <button
                type="button"
                className="btn small"
                style={{ marginRight: "auto" }}
                onClick={() => setOutcome(lastReply?.text ?? "")}
                disabled={!lastReply}
              >
                Post outcome as comment
              </button>
              <button type="button" className="btn small" onClick={() => void end(false)}>
                End
              </button>
              <button type="button" className="btn small primary" onClick={() => void send()} disabled={!text.trim() || chat?.state === "ended"}>
                Send
              </button>
            </div>
          </div>
        ) : (
          <div className="composer" style={{ margin: 12 }} key="outcome">
            <textarea
              ref={outcomeRef}
              value={outcome}
              onChange={(e) => setOutcome(e.target.value)}
              aria-label="Outcome to post"
              onKeyDown={(e) => {
                e.stopPropagation();
                if (e.key === "Escape") setOutcome(null);
              }}
            />
            <div className="composer-foot">
              <span className="seg" role="radiogroup" aria-label="Post as" style={{ marginRight: "auto" }}>
                <button type="button" aria-pressed={kind === "decision"} onClick={() => setKind("decision")}>
                  Decision
                </button>
                <button type="button" aria-pressed={kind === "comment"} onClick={() => setKind("comment")}>
                  Comment
                </button>
              </span>
              <button type="button" className="btn small" onClick={() => setOutcome(null)}>
                Back
              </button>
              <button type="button" className="btn small primary" disabled={!outcome.trim()} onClick={() => void end(true)}>
                Post and end chat
              </button>
            </div>
          </div>
        )}
        <div className="drawer-foot due">
          <Kbd keys={["esc"]} /> close, the chat stays open · <Kbd keys={[MOD, "K"]} /> commands
        </div>
      </aside>
    </>
  );
}
