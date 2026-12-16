import assert from "node:assert/strict";
import test from "node:test";
import { globalCheckouts } from "../src/studio/skills_profile/global-checkouts.mjs";

test("concurrent skills share only identical sources and retry the download once", async () => {
  let calls = 0;
  const removed = [];
  const pool = globalCheckouts(async (url, ref) => {
    if (++calls === 1) throw new Error("fatal: TLS connect error");
    return url + "/" + ref;
  }, dir => removed.push(dir), async () => {});
  const batch = await Promise.all(Array.from({ length: 30 }, () => pool.get("a", "main")));
  assert.deepEqual(batch, Array(30).fill("a/main"));
  assert.equal(calls, 2);
  assert.equal(await pool.get("a", "dev"), "a/dev");
  assert.equal(await pool.get("b", "main"), "b/main");
  assert.deepEqual(removed, []);
  await pool.close();
  assert.deepEqual(removed.sort(), ["a/dev", "a/main", "b/main"]);
});

test("persistent failures remain failures, with no credential or certificate retry", async () => {
  for (const [reason, attempts] of [
    ["TLS connect error", 2],
    ["TLS connect error: certificate verification failed", 1],
    ["Authentication failed", 1],
    ["Repository not found", 1],
  ]) {
    let calls = 0;
    const pool = globalCheckouts(async () => {
      calls++;
      throw new Error(reason);
    }, () => assert.fail("no directory to release"), async () => {});
    await assert.rejects(pool.get("a"), { message: reason });
    await assert.rejects(pool.get("a"), { message: reason });
    await pool.close();
    assert.equal(calls, attempts);
  }
});
