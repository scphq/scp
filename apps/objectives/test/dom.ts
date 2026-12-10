import { afterAll, beforeAll } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";

/** a DOM for this file only: registered before its tests and removed after, so other suites see no window */
export function registerDom(url = "http://localhost/inbox"): void {
  beforeAll(() => {
    GlobalRegistrator.register({ url, width: 1440, height: 900 });
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  });
  afterAll(async () => {
    await GlobalRegistrator.unregister();
  });
}
