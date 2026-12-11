import { expect } from "bun:test";
import { waitFor } from "../targets";
import { type BrokerFixture, brokerSuite, test } from "./suite";

const MESSAGES = 100;
const BODY = "x".repeat(16_000);

/** `b` stuck part way through its inbox reply, which is far larger than a socket buffers, so the rest waits in the broker */
async function stuck(broker: BrokerFixture) {
  const a = await broker.agent("a");
  const b = await broker.agent("b");
  for (let i = 0; i < MESSAGES; i++) await a.request("send", { to: "b", body: BODY });
  const stalled = b.stall();
  const inbox = b.request<{ messages: { body: { text: string } }[] }>("inbox", {}, { timeoutMs: 25_000 });
  inbox.catch(() => {});
  await stalled;
  return { b, inbox };
}

brokerSuite("broker shutdown", (start) => {
  test("a reply queued for a slow reader arrives whole when the broker stops", async () => {
    const broker = await start();
    const { b, inbox } = await stuck(broker);
    const stopped = broker.target.stop();
    await Bun.sleep(300);
    b.resume();
    const { messages } = await inbox;
    expect(messages.map((message) => message.body.text.length)).toEqual(Array(MESSAGES).fill(BODY.length));
    await stopped;
    await waitFor(() => b.closed, "the stopped broker's connection to close");
  });

  test("a reader that never takes its reply holds a stopping broker for a bounded time only", async () => {
    const broker = await start();
    const { b } = await stuck(broker);
    const began = Date.now();
    await broker.target.stop();
    expect(Date.now() - began).toBeLessThan(5000);
    b.resume();
  });
});
