export function createDrainWindow(startedAtMs, deadlineAtMs, requiredSamples = 5) {
  let consecutiveEmpty = 0;
  let completedAtMs = null;
  return {
    observe(sample) {
      if (completedAtMs !== null) return;
      const empty = sample.startedAtMs >= startedAtMs && sample.completedAtMs <= deadlineAtMs
        && sample.ready === 200 && sample.mockReady === 200
        && sample.openArrivals === 0 && sample.clientInFlight === 0
        && sample.queued === 0 && sample.globalInFlight === 0
        && sample.pendingReleases === 0 && sample.upstreamInFlight === 0;
      consecutiveEmpty = empty ? consecutiveEmpty + 1 : 0;
      if (consecutiveEmpty >= requiredSamples) completedAtMs = sample.completedAtMs;
    },
    result() {
      return { startedAtMs, deadlineAtMs, requiredSamples, consecutiveEmpty, completedAtMs,
        completedWithinDeadline: completedAtMs !== null };
    },
  };
}
