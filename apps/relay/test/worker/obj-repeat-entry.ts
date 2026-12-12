import { FederatedCore } from "@scp-dev/hub";

export { default, OrgHub } from "../../src/index";

/** Reoffer each committed event before the next one. */
const take = FederatedCore.prototype.takeObjOutbox;
FederatedCore.prototype.takeObjOutbox = function () {
  const out = take.call(this);
  out.events = out.events.flatMap((event) => [event, event]);
  return out;
};
