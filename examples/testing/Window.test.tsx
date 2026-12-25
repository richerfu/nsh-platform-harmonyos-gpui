import { expect, open, test } from "nsh/test";

test("closing a child window keeps the main surface alive on desktop", async () => {
  const app = await open("./Window.tsx");
  if (!app.shows("id:desktop")) return;
  await app.press("Open");
  await app.waitFor("Opened");
  await app.waitUntil(() => app.window("child").state() != null);
  expect(app.windowIds()).toContain("child");
  const png = await app.window("child").screenshot();
  expect(Array.from(png.slice(0, 8))).toEqual([137, 80, 78, 71, 13, 10, 26, 10]);
  await app.window("child").pressClose();
  await app.waitFor("Closed");
});
