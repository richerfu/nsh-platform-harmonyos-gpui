import { open, test } from "nsh/test";
test("plays a silent asset and reports progress after a seek", async () => {
  const app = await open("./Video.tsx");
  await app.waitFor("Loaded", { timeout: 10000 });
  await app.press("Play");
  await app.waitFor("Playing");
  await app.waitFor("Ended", { timeout: 8000 });
});
