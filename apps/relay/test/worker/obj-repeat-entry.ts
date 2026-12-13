import { FederatedCore } from "@scp-dev/hub";

export { default, OrgHub } from "../../src/index";

/** Reoffer each committed event in the same flush and again with the next change. */
const take = FederatedCore.prototype.takeObjOutbox;
const previous = new WeakMap<FederatedCore, ReturnType<typeof take>["events"]>();
FederatedCore.prototype.takeObjOutbox = function () {
  const out = take.call(this);
  if (out.events.length) {
    const events = out.events;
    out.events = [...(previous.get(this) ?? []), ...events.flatMap((event) => [event, event])];
    previous.set(this, events);
  }
  return out;
};
