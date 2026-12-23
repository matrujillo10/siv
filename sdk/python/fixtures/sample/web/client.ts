export function loadContour(layer: number) {
  const job = fetch(`/contours/${layer}.geojson`, { cache: "reload" });
  return job;
}
