// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";

const { pollTorrentLogs } = await import("./torrentLogPoll.ts");

const flush = () => new Promise((r) => setImmediate(r));

// A manual timer so each poll runs only when the test says so.
const manualTimer = () => {
  let pending = null;
  return {
    setTimer: (fn) => {
      pending = fn;
      return 1;
    },
    clearTimer: () => {
      pending = null;
    },
    fire: async () => {
      const fn = pending;
      pending = null;
      await fn?.();
      await flush();
    },
    get pending() {
      return pending;
    },
  };
};

test("fetches all retained lines first, then only newer ones", async () => {
  const timer = manualTimer();
  const asked = [];
  const responses = [[{ id: 0 }, { id: 1 }], [], [{ id: 2 }]];
  const received = [];
  const cancel = pollTorrentLogs({
    fetchLines: async (last) => {
      asked.push(last);
      return responses.shift() ?? [];
    },
    onLines: (lines) => received.push(...lines.map((l) => l.id)),
    onError: (e) => assert.fail(String(e)),
    setTimer: timer.setTimer,
    clearTimer: timer.clearTimer,
  });
  await flush();
  await timer.fire();
  await timer.fire();
  assert.deepEqual(asked, [undefined, 1, 1]);
  assert.deepEqual(received, [0, 1, 2]);
  cancel();
  assert.equal(timer.pending, null);
});

test("reports an error and keeps polling", async () => {
  const timer = manualTimer();
  const errors = [];
  let calls = 0;
  const cancel = pollTorrentLogs({
    fetchLines: async () => {
      calls += 1;
      if (calls === 1) throw new Error("boom");
      return [{ id: 5 }];
    },
    onLines: () => {},
    onError: (e) => errors.push(e.message),
    setTimer: timer.setTimer,
    clearTimer: timer.clearTimer,
  });
  await flush();
  assert.deepEqual(errors, ["boom"]);
  assert.notEqual(timer.pending, null);
  await timer.fire();
  assert.equal(calls, 2);
  cancel();
});
