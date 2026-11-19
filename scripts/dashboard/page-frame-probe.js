(() => {
  const probe = {
    frameIntervals: [],
    longFrames: [],
    resizeEvents: 0,
    framesWithNewSize: 0,
    scrollEvents: 0,
    pointerMoves: 0,
    hasLongAnimationFrames: false,
    startedAt: performance.now(),
  };

  probe.reset = () => {
    probe.frameIntervals.length = 0;
    probe.longFrames.length = 0;
    probe.resizeEvents = 0;
    probe.framesWithNewSize = 0;
    probe.scrollEvents = 0;
    probe.pointerMoves = 0;
    probe.startedAt = performance.now();
    return "reset";
  };

  probe.read = () =>
    JSON.stringify({
      elapsedMs: performance.now() - probe.startedAt,
      frameIntervals: probe.frameIntervals,
      longFrames: probe.longFrames,
      resizeEvents: probe.resizeEvents,
      framesWithNewSize: probe.framesWithNewSize,
      scrollEvents: probe.scrollEvents,
      pointerMoves: probe.pointerMoves,
      hasLongAnimationFrames: probe.hasLongAnimationFrames,
      scrollY: window.scrollY,
      innerWidth: window.innerWidth,
      innerHeight: window.innerHeight,
    });

  let previousFrameAt = 0;
  let lastWidth = window.innerWidth;
  let lastHeight = window.innerHeight;
  const onFrame = (frameAt) => {
    if (previousFrameAt !== 0) {
      probe.frameIntervals.push(frameAt - previousFrameAt);
    }
    previousFrameAt = frameAt;
    if (window.innerWidth !== lastWidth || window.innerHeight !== lastHeight) {
      probe.framesWithNewSize += 1;
      lastWidth = window.innerWidth;
      lastHeight = window.innerHeight;
    }
    requestAnimationFrame(onFrame);
  };
  requestAnimationFrame(onFrame);

  window.addEventListener("resize", () => {
    probe.resizeEvents += 1;
  });
  window.addEventListener(
    "scroll",
    () => {
      probe.scrollEvents += 1;
    },
    { passive: true },
  );
  window.addEventListener(
    "pointermove",
    () => {
      probe.pointerMoves += 1;
    },
    { passive: true },
  );

  const supported = PerformanceObserver.supportedEntryTypes ?? [];
  if (supported.includes("long-animation-frame")) {
    probe.hasLongAnimationFrames = true;
    new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        let scriptMs = 0;
        for (const script of entry.scripts) {
          scriptMs += script.duration;
        }
        const frameEnd = entry.startTime + entry.duration;
        const styleAndLayoutMs =
          entry.styleAndLayoutStart > 0 ? frameEnd - entry.styleAndLayoutStart : 0;
        probe.longFrames.push({
          duration: entry.duration,
          blocking: entry.blockingDuration,
          script: scriptMs,
          styleAndLayout: styleAndLayoutMs,
        });
      }
    }).observe({ type: "long-animation-frame" });
  }

  window.dashboardFrameProbe = probe;
  return "installed";
})()
