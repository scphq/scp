import { describe, expect, test } from "bun:test";
import { registerDom } from "./dom";

registerDom();

async function mount(path: string, issues = 0, fast = false, prep?: (server: import("../src/data/mock-server").MockServer) => void) {
  const { act } = await import("react");
  const { createRoot } = await import("react-dom/client");
  const { App } = await import("../src/app");
  const { MockServer, MOCK_NOW } = await import("../src/data/mock-server");
  const { createRpcSource } = await import("../src/data/rpc-source");
  const { Store } = await import("../src/data/store");
  const { setClock } = await import("../src/ui/kit");
  const { setUi } = await import("../src/ui/app-state");
  setClock(Date.parse(MOCK_NOW) + 3_600_000);
  setUi({ palette: { open: false, mode: "root" }, create: { open: false }, picker: null, help: false, focus: null, selection: [], chat: null });
  history.replaceState(null, "", path);
  dispatchEvent(new PopStateEvent("popstate"));
  const server = new MockServer({ issues, ...(fast ? { wakeMs: 20, replyMs: 20, chatStartMs: 10 } : {}) });
  prep?.(server);
  const store = new Store(createRpcSource(server));
  document.body.innerHTML = '<div id="root"></div>';
  const root = createRoot(document.getElementById("root")!);
  await act(async () => {
    root.render(<App store={store} />);
  });
  for (let i = 0; i < 50 && !document.querySelector(".app"); i++)
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
  const press = async (key: string, init: KeyboardEventInit = {}) => {
    await act(async () => {
      (document.activeElement ?? window).dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }));
      await new Promise((r) => setTimeout(r, 0));
    });
  };
  const settle = () =>
    act(async () => {
      await new Promise((r) => setTimeout(r, 20));
    });
  return { store, server, root, press, settle, act, unmount: () => act(() => root.unmount()) };
}

describe("components", () => {
  test("a 10k-issue list keeps the DOM to the rows in view", async () => {
    const m = await mount("/s/scp", 10_000);
    const { setUi } = await import("../src/ui/app-state");
    expect(m.store.index.ws.issues.length).toBe(10_040);
    await m.act(async () => {
      (document.querySelectorAll(".seg [role=tab]")[2] as HTMLElement).click();
    });
    const rows = document.querySelectorAll(".row").length;
    expect(rows).toBeGreaterThan(5);
    expect(rows).toBeLessThan(120);
    const scroller = document.querySelector(".content[role=listbox]") as HTMLElement;
    const first = document.querySelector(".row .key")!.textContent;
    await m.act(async () => {
      scroller.scrollTop = 36 * 3000;
      scroller.dispatchEvent(new Event("scroll"));
    });
    expect(document.querySelector(".row .key")!.textContent).not.toBe(first);
    expect(document.querySelectorAll(".row").length).toBeLessThan(120);
    setUi({ focus: null });
    await m.unmount();
  });

  test("every row shows its owner and its agent with presence", async () => {
    const m = await mount("/s/scp");
    const row = [...document.querySelectorAll(".row")].find((r) => r.textContent?.includes("Objectives data model"))!;
    expect(row.querySelector(".av")?.getAttribute("aria-label")).toBe("Maintainer");
    expect(row.querySelector(".agent-av .pres.online")).not.toBeNull();
    expect(row.querySelector(".agent-av .sr")?.textContent).toContain("working: objectives storage");
    await m.unmount();
  });

  test("J then S then a number changes the focused issue's status", async () => {
    const m = await mount("/s/scp");
    await m.press("j");
    const { ui } = await import("../src/ui/app-state");
    const id = ui().focus!;
    expect(id).toBeTruthy();
    await m.press("s");
    expect(document.querySelector("[role=dialog] input")).not.toBeNull();
    const target = [...document.querySelectorAll("[role=option]")].find((o) => o.textContent?.includes("In Review"))!;
    const hint = target.querySelector(".opt-hint")!.textContent!;
    await m.press(hint);
    await m.settle();
    expect(m.store.index.issue.get(id)!.stateId).toBe("in_review");
    expect(m.server.db.items.get(id)!.state).toBe("in_review");
    expect(document.querySelector("[role=dialog]")).toBeNull();
    await m.unmount();
  });

  test("the palette finds an issue by key and opens it in the side panel", async () => {
    const m = await mount("/s/scp");
    await m.press("k", { metaKey: true });
    const input = document.querySelector(".palette input") as HTMLInputElement;
    expect(input).not.toBeNull();
    const key = m.store.index.ws.issues.find((i) => i.title.startsWith("p95 regression"))!.key;
    await m.act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      set.call(input, key);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(document.querySelector(".palette .opt[data-active=true]")?.textContent).toContain(key);
    await m.press("Enter");
    await m.settle();
    expect(location.search).toBe(`?peek=${key}`);
    expect(document.querySelector(".detail .d-title")?.textContent).toContain("p95 regression");
    await m.unmount();
  });

  test("an issue's detail lists its external entries, each id linked to its url", async () => {
    const m = await mount("/s/hub?peek=HUB-55");
    expect(m.store.index.ws.issues.find((i) => i.key === "HUB-55")?.title).toStartWith("p95 regression");
    const rows = [...document.querySelectorAll(".detail .external .external-ref")].map((r) => [
      r.querySelector("span")?.textContent,
      r.querySelector("a")?.getAttribute("href") ?? null,
      r.querySelector(".mono")?.textContent,
    ]);
    expect(rows).toEqual([
      ["key", null, "ledger:p95"],
      ["tracker", "https://tracker.example/issue/ENG-412", "ENG-412"],
    ]);
    await m.unmount();
  });

  test("an issue without external entries shows no external block", async () => {
    const m = await mount("/s/scp?peek=SCP-139");
    expect(document.querySelector(".detail")).not.toBeNull();
    expect(document.querySelector(".detail .external")).toBeNull();
    await m.unmount();
  });

  test("C opens create, and Cmd+Enter files the issue in the space", async () => {
    const m = await mount("/s/hub");
    const before = m.store.index.ws.issues.length;
    await m.press("c");
    const title = document.querySelector(".dialog-title") as HTMLInputElement;
    expect(document.activeElement).toBe(title);
    await m.act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      set.call(title, "Wire the events channel");
      title.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await m.press("Enter", { metaKey: true });
    await m.settle();
    expect(m.store.index.ws.issues.length).toBe(before + 1);
    const created = m.store.index.ws.issues.find((i) => i.title === "Wire the events channel")!;
    expect(created.key).toMatch(/^HUB-/);
    expect(created.ownerId).toBe(m.store.index.ws.me);
    expect(document.querySelector(".dialog")).toBeNull();
    await m.unmount();
  });

  test("create in a workspace with no space shows an empty state instead of failing", async () => {
    const m = await mount("/inbox", 0, false, (server) => {
      server.db.spaces = [];
    });
    expect(m.store.index.ws.spaces).toEqual([]);
    await m.press("c");
    const dialog = document.querySelector(".dialog")!;
    expect(dialog.textContent).toContain("no space to file an issue in");
    expect(document.querySelector(".dialog-title")).toBeNull();
    await m.press("Escape");
    expect(document.querySelector(".dialog")).toBeNull();
    await m.unmount();
  });

  test("a guest files an issue with only the fields a guest may set, and the server picks its state", async () => {
    const sent: Record<string, unknown>[] = [];
    const m = await mount("/s/hub", 0, false, (server) => {
      server.db.spaces[1]!.role = "guest";
      const batch = server.batch.bind(server);
      server.batch = (calls) => {
        for (const c of calls) if (c.method === "obj_create") sent.push(c.params);
        return batch(calls);
      };
    });
    await m.press("c");
    const labels = [...document.querySelectorAll(".dialog-props .chip")].map((c) => c.getAttribute("aria-label"));
    expect(labels).toEqual(["Priority", "Labels", "Project", "Due date", "Estimate"]);
    const title = document.querySelector(".dialog-title") as HTMLInputElement;
    await m.act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      set.call(title, "Guest report");
      title.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await m.press("Enter", { metaKey: true });
    await m.settle();
    expect(sent.length).toBe(1);
    expect(Object.keys(sent[0]!).sort()).toEqual(["kind", "space", "title"]);
    await m.unmount();
  });

  test("the decision queue leads with what needs me, and Approve finishes it", async () => {
    const m = await mount("/decisions");
    const heads = [...document.querySelectorAll(".group-head > span:first-child")].map((h) => h.textContent);
    expect(heads[0]).toBe("Needs your decision");
    const item = [...document.querySelectorAll(".dq-item")].find((d) => d.textContent?.includes("Review the objectives mock UI")) as HTMLElement;
    await m.act(async () => item.click());
    await m.settle();
    expect(document.querySelector(".dq-pane .d-title")?.textContent).toBe("Review the objectives mock UI");
    const approve = [...document.querySelectorAll(".dq-pane .decide button")].find((b) => b.textContent === "Approve") as HTMLButtonElement;
    await m.act(async () => approve.click());
    await m.settle();
    const issue = m.store.index.ws.issues.find((i) => i.title === "Review the objectives mock UI")!;
    expect(issue.stateId).toBe("done");
    await m.settle();
    await m.settle();
    expect(m.store.index.decisions.some((d) => d.issue.id === issue.id)).toBe(false);
    await m.unmount();
  });

  test("escape closes the peek panel", async () => {
    const key = "SCP-139";
    const m = await mount(`/s/scp?peek=${key}`);
    expect(document.querySelector(".detail")).not.toBeNull();
    (document.activeElement as HTMLElement | null)?.blur?.();
    await m.press("Escape");
    expect(document.querySelector(".detail")).toBeNull();
    await m.unmount();
  });

  test("a refused comment keeps its draft", async () => {
    const m = await mount("/issue/SCP-139");
    const real = m.server.batch.bind(m.server);
    m.server.batch = async (calls) =>
      calls.some((c) => c.method === "obj_put")
        ? calls.map(() => ({ error: { code: -32010, message: "secret_refused: the body looks like a credential" } }))
        : real(calls);
    const box = document.querySelector(".composer textarea") as HTMLTextAreaElement;
    await m.act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
      set.call(box, "my long careful comment");
      box.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const send = [...document.querySelectorAll(".composer button")].find((b) => b.textContent === "Comment") as HTMLButtonElement;
    await m.act(async () => send.click());
    await m.settle();
    await m.settle();
    expect((document.querySelector(".composer textarea") as HTMLTextAreaElement).value).toBe("my long careful comment");
    expect(document.querySelector(".toast")?.textContent).toContain("secret_refused");
    await m.unmount();
  });

  test("Space and Enter on a focused button keep their native meaning", async () => {
    const m = await mount("/s/scp");
    await m.press("j");
    const btn = document.querySelector(".bar .btn") as HTMLButtonElement;
    btn.focus();
    await m.press(" ");
    await m.press("Enter");
    expect(location.search).toBe("");
    expect(location.pathname).toBe("/s/scp");
    await m.unmount();
  });

  test("leaving a page drops its focus and selection", async () => {
    const m = await mount("/s/scp");
    await m.press("j");
    await m.press("x");
    const { ui } = await import("../src/ui/app-state");
    expect(ui().selection.length).toBe(1);
    const { navigate } = await import("../src/ui/router");
    await m.act(async () => navigate("/s/hub"));
    expect(ui().selection).toEqual([]);
    expect(ui().focus).toBeNull();
    await m.unmount();
  });

  const typeInto = async (m: Awaited<ReturnType<typeof mount>>, el: HTMLInputElement | HTMLTextAreaElement, value: string) => {
    await m.act(async () => {
      const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      Object.getOwnPropertyDescriptor(proto, "value")!.set!.call(el, value);
      el.dispatchEvent(new Event("input", { bubbles: true }));
    });
  };
  const until = async (m: Awaited<ReturnType<typeof mount>>, ok: () => boolean) => {
    for (let k = 0; k < 60 && !ok(); k++) await m.settle();
    expect(ok()).toBe(true);
  };
  const pick = async (m: Awaited<ReturnType<typeof mount>>, title: string) => {
    const item = [...document.querySelectorAll(".dq-item")].find((d) => d.textContent?.includes(title)) as HTMLElement;
    await m.act(async () => item.click());
    await until(m, () => !!document.querySelector(".dq-pane .agent-bar .who"));
  };

  test("a decision shows the agent's question, its PRs with CI and the related items without leaving the page", async () => {
    const m = await mount("/decisions", 0, true);
    await pick(m, "p95 regression");
    const pane = document.querySelector(".dq-pane")!;
    expect(pane.querySelector(".ctx-card.q")?.textContent).toContain("waiting on bench box access");
    expect(pane.textContent).toContain("CI failing");
    expect(pane.textContent).toContain("1 failing CI");
    expect(pane.querySelector(".agent-bar .wake")?.textContent).toBe("Sleeping");
    expect(pane.textContent).toContain("Recent activity");
    await m.unmount();
  });

  test("Wake wakes a sleeping agent, and the badge follows it to awake", async () => {
    const m = await mount("/decisions", 0, true);
    await pick(m, "p95 regression");
    const wake = [...document.querySelectorAll(".dq-pane .agent-bar button")].find((b) => b.textContent?.includes("Wake")) as HTMLButtonElement;
    await m.act(async () => wake.click());
    await until(m, () => document.querySelector(".dq-pane .agent-bar .wake")?.textContent === "Awake");
    expect(document.querySelector(".dq-pane .feed")?.textContent).toContain("woke");
    await m.unmount();
  });

  test("an unwakeable agent offers a fresh lane from the issue", async () => {
    const { MockServer } = await import("../src/data/mock-server");
    const key = [...new MockServer().db.items.values()].find((i) => i.title.startsWith("Run multi-machine conformance"))!.short_id;
    const m = await mount(`/issue/${key}`, 0, true);
    await until(m, () => !!document.querySelector(".agent-bar .wake"));
    expect(document.querySelector(".agent-bar .wake")?.textContent).toBe("Can't wake");
    const fresh = [...document.querySelectorAll(".agent-bar button")].find((b) => b.textContent?.includes("fresh lane")) as HTMLButtonElement;
    await m.act(async () => fresh.click());
    await until(m, () => document.querySelector(".agent-bar .who b")?.textContent?.startsWith("mesh-dns-2") ?? false);
    await m.unmount();
  });

  test("Ask agent puts the question and the live answer inline", async () => {
    const m = await mount("/decisions", 0, true);
    await pick(m, "Pick the hosted compat mode");
    const input = document.querySelector(".dq-pane .ask-input input") as HTMLInputElement;
    await typeInto(m, input, "Why are you blocked?");
    input.focus();
    await m.press("Enter");
    await until(m, () => !!document.querySelector(".dq-pane .ask-a:not(.pending)"));
    expect(document.querySelector(".dq-pane .ask-q")?.textContent).toContain("Why are you blocked?");
    expect(document.querySelector(".dq-pane .ask-a")?.textContent).toContain("I stopped on");
    await m.unmount();
  });

  test("a side chat forks the session, replies whole, and posts its outcome as a decision", async () => {
    const m = await mount("/decisions", 0, true);
    await pick(m, "Pick the hosted compat mode");
    const side = [...document.querySelectorAll(".dq-pane .agent-bar button")].find((b) => b.textContent?.includes("Side chat")) as HTMLButtonElement;
    await m.act(async () => side.click());
    await until(m, () => (document.querySelectorAll(".drawer .msg").length ?? 0) >= 1);
    expect(document.querySelector(".drawer .drawer-sub")?.textContent).toContain("The live agent is not touched");
    const box = document.querySelector(".drawer textarea") as HTMLTextAreaElement;
    await typeInto(m, box, "What do the tests say?");
    box.focus();
    await m.press("Enter");
    await until(m, () => [...document.querySelectorAll(".drawer .msg.chat")].some((x) => x.textContent?.includes("unit and conformance runs")));
    const post = [...document.querySelectorAll(".drawer button")].find((b) => b.textContent === "Post outcome as comment") as HTMLButtonElement;
    await m.act(async () => post.click());
    const done = [...document.querySelectorAll(".drawer button")].find((b) => b.textContent === "Post and end chat") as HTMLButtonElement;
    await m.act(async () => done.click());
    await until(m, () => !document.querySelector(".drawer"));
    const issue = m.store.index.ws.issues.find((i) => i.title.startsWith("Pick the hosted compat mode"))!;
    const posted = m.server.db.comments.filter((c) => c.item === issue.id).at(-1)!;
    expect([posted.kind, posted.author]).toEqual(["decision", m.store.index.ws.me]);
    expect(m.server.db.chats.at(-1)!.state).toBe("ended");
    await m.unmount();
  });

  test("the decision list is a focusable listbox that arrows move through", async () => {
    const m = await mount("/decisions", 0, true);
    const list = document.querySelector(".dq-list") as HTMLElement;
    expect(list.tabIndex).toBe(0);
    const first = list.getAttribute("aria-activedescendant");
    expect(first).toMatch(/^dq-/);
    list.focus();
    await m.press("ArrowDown");
    expect(list.getAttribute("aria-activedescendant")).not.toBe(first);
    await m.unmount();
  });

  test("posting a side chat outcome takes focus, and Escape goes back to the chat", async () => {
    const m = await mount("/decisions", 0, true);
    await pick(m, "Pick the hosted compat mode");
    const side = [...document.querySelectorAll(".dq-pane .agent-bar button")].find((b) => b.textContent?.includes("Side chat")) as HTMLButtonElement;
    await m.act(async () => side.click());
    await until(m, () => document.querySelectorAll(".drawer .msg.chat").length >= 1);
    const post = [...document.querySelectorAll(".drawer button")].find((b) => b.textContent === "Post outcome as comment") as HTMLButtonElement;
    await m.act(async () => post.click());
    const outcome = document.querySelector('.drawer textarea[aria-label="Outcome to post"]');
    expect(document.activeElement).toBe(outcome);
    await m.press("Escape");
    expect(document.activeElement).toBe(document.querySelector('.drawer textarea[aria-label="Message the side chat"]'));
    expect(document.querySelector(".drawer")).not.toBeNull();
    const again = [...document.querySelectorAll(".drawer button")].find((b) => b.textContent === "Post outcome as comment") as HTMLButtonElement;
    await m.act(async () => again.click());
    expect(document.activeElement).toBe(document.querySelector('.drawer textarea[aria-label="Outcome to post"]'));
    await m.unmount();
  });

  test("against a server without chat, ask, wake or cycles, the page hides them", async () => {
    const m = await mount("/decisions", 0, true);
    const gone = new Set(["obj_context", "obj_chat_start", "obj_ask", "obj_wake"]);
    const real = m.server.batch.bind(m.server);
    m.server.batch = async (calls) => {
      const out = await real(calls);
      return calls.map((c, k) => (gone.has(c.method) ? { error: { code: -32601, message: "Unknown method." } } : out[k]!));
    };
    await m.act(async () => {
      await m.store.loadContext(m.store.index.decisions[0]!.issue.id).catch(() => {});
      await m.store.mutate({ op: "agent.wake", issueId: m.store.index.decisions[0]!.issue.id }).catch(() => {});
      await m.store.mutate({ op: "agent.ask", issueId: m.store.index.decisions[0]!.issue.id, text: "x" }).catch(() => {});
      await m.store.source.chatStart(m.store.index.decisions[0]!.issue.id).catch(() => {});
    });
    await m.settle();
    const bar = document.querySelector(".dq-pane .agent-bar")!;
    expect(bar.textContent).not.toContain("Side chat");
    expect(bar.querySelector(".ask-input")).toBeNull();
    expect(bar.textContent).not.toContain("Wake");
    await m.unmount();
  });

  test("closing the side chat puts focus back on the button that opened it", async () => {
    const m = await mount("/decisions", 0, true);
    await pick(m, "Pick the hosted compat mode");
    const side = [...document.querySelectorAll(".dq-pane .agent-bar button")].find((b) => b.textContent?.includes("Side chat")) as HTMLButtonElement;
    side.focus();
    await m.act(async () => side.click());
    await until(m, () => !!document.querySelector(".drawer"));
    await m.press("Escape");
    await until(m, () => !document.querySelector(".drawer"));
    expect(document.activeElement?.textContent).toContain("Side chat");
    await m.unmount();
  });
});

test("links from the server open only on http and https", async () => {
  const { safeUrl } = await import("../src/ui/detail");
  expect(safeUrl("https://github.com/scphq/scp/pull/1")).toBe("https://github.com/scphq/scp/pull/1");
  expect(safeUrl("javascript:alert(1)")).toBeUndefined();
  expect(safeUrl("scp:acme/scp/SCP-1")).toBeUndefined();
  expect(safeUrl(" JAVASCRIPT:alert(1)")).toBeUndefined();
});
