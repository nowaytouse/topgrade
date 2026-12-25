// One batch owns its GitHub checkouts. Skills still resolve their individual subpaths.
export function globalCheckouts(clone, cleanup, wait = () => new Promise(resolve => setTimeout(resolve, 1500))) {
  const pending = new Map();
  async function fetch(url, ref) {
    try {
      return await clone(url, ref);
    } catch (error) {
      const message = String(error.message);
      if (error.isAuthError || /certificate|permission denied|authentication failed|repository not found/i.test(message) ||
          !/TLS connect error|SSL_ERROR_SYSCALL|connection reset by peer|timed out|early EOF|HTTP (?:502|503|504)\b/i.test(message)) {
        throw error;
      }
      console.warn("Transient GitHub clone failure; retrying this checkout once");
      await wait();
      return clone(url, ref);
    }
  }
  return {
    get(url, ref) {
      const key = JSON.stringify([url, ref]);
      if (!pending.has(key)) pending.set(key, fetch(url, ref));
      return pending.get(key);
    },
    async close() {
      const results = await Promise.allSettled(pending.values());
      await Promise.all(results.filter(r => r.status === "fulfilled").map(r => cleanup(r.value)));
    },
  };
}
