(() => {
  const probe = {
    clicks: [],
    eventEntries: [],
    hasEventTiming: false,
  };

  probe.read = () => {
    const counter = Array.from(document.querySelectorAll("span")).find((span) =>
      span.textContent.startsWith("clicks: "),
    );
    return JSON.stringify({
      clicks: probe.clicks,
      eventEntries: probe.eventEntries,
      hasEventTiming: probe.hasEventTiming,
      counterText: counter ? counter.textContent : "",
    });
  };

  let handlerStartedAt = 0;
  window.addEventListener(
    "click",
    () => {
      handlerStartedAt = performance.now();
    },
    true,
  );
  window.addEventListener("click", (event) => {
    const inputAt = event.timeStamp;
    const startedAt = handlerStartedAt;
    const handlersEndedAt = performance.now();
    requestAnimationFrame(() => {
      const channel = new MessageChannel();
      channel.port1.onmessage = () => {
        probe.clicks.push({
          inputToHandlers: startedAt - inputAt,
          handlers: handlersEndedAt - startedAt,
          inputToFrameEnd: performance.now() - inputAt,
        });
      };
      channel.port2.postMessage(0);
    });
  });

  const supported = PerformanceObserver.supportedEntryTypes ?? [];
  if (supported.includes("event")) {
    probe.hasEventTiming = true;
    new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        if (entry.name !== "click") {
          continue;
        }
        probe.eventEntries.push({
          duration: entry.duration,
          inputDelay: entry.processingStart - entry.startTime,
          processing: entry.processingEnd - entry.processingStart,
        });
      }
    }).observe({ type: "event", durationThreshold: 16 });
  }

  window.dashboardClickProbe = probe;
  return "installed";
})()
