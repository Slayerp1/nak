(() => {
  const navigation = performance.getEntriesByType("navigation")[0];
  const paints = {};
  for (const entry of performance.getEntriesByType("paint")) {
    paints[entry.name] = entry.startTime;
  }
  const resources = performance.getEntriesByType("resource").map((entry) => ({
    file: entry.name.split("/").pop().split("?")[0],
    transferSize: entry.transferSize,
    responseEnd: entry.responseEnd,
  }));
  return JSON.stringify({
    timeOrigin: performance.timeOrigin,
    firstPaint: paints["first-paint"] ?? null,
    firstContentfulPaint: paints["first-contentful-paint"] ?? null,
    domContentLoaded: navigation ? navigation.domContentLoadedEventEnd : null,
    loadEventEnd: navigation ? navigation.loadEventEnd : null,
    resources,
    elements: document.getElementsByTagName("*").length,
    openButtons: Array.from(document.querySelectorAll("button")).filter(
      (button) => button.textContent.trim() === "Open",
    ).length,
  });
})()
