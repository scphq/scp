import { useEffect, useState } from "react";
import { type Store, StoreContext, useIndex } from "./data/store";
import { Cycles } from "./pages/cycles";
import { Inbox } from "./pages/inbox";
import { Decisions, Empty, IssuePage, MyIssues, Peek, SpaceIssues, ViewPage, ViewsList } from "./pages/issues";
import { InitiativePage, Initiatives, ProjectPage, ProjectsList, Roadmap } from "./pages/projects";
import { Settings } from "./pages/settings";
import { SideChat } from "./ui/agent";
import { setUi } from "./ui/app-state";
import { CreateDialog } from "./ui/create";
import { useKeys } from "./ui/keys";
import { Palette } from "./ui/palette";
import { PickerHost } from "./ui/picker";
import { onPathChange, type Route, useLocation } from "./ui/router";
import { Help, Sidebar, Toast } from "./ui/shell";

function Page({ route }: { route: Route }) {
  switch (route.page) {
    case "inbox":
      return <Inbox />;
    case "my":
      return <MyIssues tab={route.tab} />;
    case "decisions":
      return <Decisions />;
    case "issues":
      return <SpaceIssues key={route.space} slug={route.space} layout={route.layout} />;
    case "projects":
      return <ProjectsList slug={route.space} />;
    case "project":
      return <ProjectPage projectKey={route.key} tab={route.tab} />;
    case "initiatives":
      return <Initiatives />;
    case "initiative":
      return <InitiativePage initiativeKey={route.key} />;
    case "cycles":
      return <Cycles slug={route.space} />;
    case "roadmap":
      return <Roadmap />;
    case "views":
      return <ViewsList />;
    case "view":
      return <ViewPage key={route.id} id={route.id} />;
    case "issue":
      return <IssuePage issueKey={route.key} />;
    case "settings":
      return <Settings tab={route.tab} slug={route.space} />;
    default:
      return <Empty title="Not found" />;
  }
}

onPathChange(() => setUi({ selection: [], focus: null }));

function Frame() {
  const { route, params } = useLocation();
  const ix = useIndex();
  const peek = params.get("peek");
  const hasPeek = !!peek && route.page !== "issue" && route.page !== "inbox" && !!ix.byKey.get(peek.toLowerCase());
  return (
    <div className="app">
      <Sidebar />
      <main className="main" id="main">
        <div className={`split${hasPeek ? " peek" : ""}`}>
          <div className="main" style={{ minHeight: 0 }}>
            <Page route={route} />
          </div>
          {hasPeek && <Peek issueKey={peek} />}
        </div>
      </main>
      <Palette />
      <CreateDialog />
      <PickerHost />
      <Help />
      <SideChat />
      <Toast />
    </div>
  );
}

function Keys({ store }: { store: Store }) {
  useKeys(store);
  return null;
}

export function App({ store }: { store: Store }) {
  const [state, setState] = useState<"loading" | "ready" | string>("loading");
  useEffect(() => {
    store.start().then(
      () => setState("ready"),
      (e: unknown) => setState(e instanceof Error ? e.message : "The relay could not load objectives."),
    );
    return () => store.stop();
  }, [store]);
  if (state === "loading") return <div className="loading">loading objectives</div>;
  if (state !== "ready")
    return (
      <div className="loading" role="alert">
        {state}
      </div>
    );
  return (
    <StoreContext.Provider value={store}>
      <Keys store={store} />
      <Frame />
    </StoreContext.Provider>
  );
}
