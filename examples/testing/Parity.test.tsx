import { expect, open, test } from "nsh/test";

test("parity: custom IME, TextInput emoji backspace, concave clipPath, gradient text, slider, nav stack back over modal, dialogs, video naturalSize", async () => {
  const app = await open("./Parity.tsx");

  // 1. Hidden pointerEvents="none" sink takes programmatic focus and receives typed keys via keyboard.press.
  await app.press("id:focus-sink");
  await app.waitFor("IME:focused||idle");
  await app.keyboard.press("o");
  await app.keyboard.press("k");
  await app.waitFor("IME:focused|ok|idle");

  // 2. Ordinary TextInput composition + surrogate-pair emoji A😀B Backspace.
  await app.compose("id:parity-input", "ni");
  await app.waitFor("Input:|ni");
  await app.compose("id:parity-input", "");
  await app.type("id:parity-input", "A😀B");
  await app.waitFor("Input:A😀B|idle");
  await app.keyboard.press("Backspace");
  await app.waitFor("Input:A😀|idle");
  await app.keyboard.press("Backspace");
  await app.waitFor("Input:A|idle");

  // 3. Concave EvenOdd polygon clipPath: top-center notch hits bg, lower body hits shape.
  await app.press("id:concave-bg", { position: { x: 50, y: 15 } });
  await app.waitFor("Clip:bg");
  await app.press("id:concave-shape", { position: { x: 50, y: 80 } });
  await app.waitFor("Clip:shape");

  // 4. Gradient text node is mounted and visible.
  expect(app.shows("Gradient Heading")).toBe(true);

  // 5. Slider pointer drag updates value.
  await app.drag("id:parity-slider", { x: 80 });
  await app.waitUntil(() => {
    const text = app.texts("id:slider-result")[0] ?? "";
    const val = Number(text.replace("Slider:", ""));
    return Number.isFinite(val) && val > 20;
  });

  // 6. NavStack push + Back dismissing an open modal without popping the pushed page.
  await app.press("id:push-detail");
  await app.waitFor("Detail Page");
  await app.press("id:open-detail-modal");
  await app.waitFor("Detail Modal Body");
  await app.back();
  await app.waitFor("DetailModal:closed");
  expect(app.shows("Detail Page")).toBe(true);
  await app.back();
  await app.waitFor("Gradient Heading");

  // 7. Destructive dialog answers cleanly via Cancel button.
  app.onDialog((d) => {
    if (d.title === "Remove item") return "Cancel";
    if (d.title === "Rename") return "Confirm";
    return d.buttons[0] ?? null;
  });
  await app.press("id:open-destructive-dialog");
  await app.waitFor("Dialog:destructive:cancel");

  // 8. Alert DialogInput renders input box, accepts Confirm click, and returns value.
  await app.press("id:open-input-dialog");
  await app.waitFor("Dialog:ok:seed");

  // 9. Video reports real naturalSize (clip.mp4 is 64x64) on graphical targets.
  await app.waitFor("Video:64x64", { timeout: 10000 });
});
