// Applies the generated theme (theme.js) to every window, and again whenever
// another theme takes over: on a profile's first start Firefox enables its
// default theme after this script has run.
const isOurs = current =>
  Object.entries(theme.colors).every(([key, value]) => current?.colors?.[key] === value);

browser.theme.onUpdated.addListener(({ theme: current, windowId }) => {
  if (windowId === undefined && !isOurs(current)) {
    browser.theme.update(theme);
  }
});
browser.theme.update(theme);
