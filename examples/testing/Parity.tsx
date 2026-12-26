import { mount, signal, Text, Video, View, type ViewRef } from "nsh";
import { AlertDialog, createNavStack, Dialog, Input, NavPage, NavStack, Slider } from "nsh/base";

function ParityApp() {
  const stack = createNavStack<string>(["home"]);
  const imeLog = signal("");
  const composing = signal("idle");
  const hiddenSinkFocused = signal(false);
  const inputText = signal("");
  const inputComposing = signal("idle");
  const dialogStatus = signal("idle");
  const detailModal = signal(false);
  const detailModalState = signal("idle");
  const clipHit = signal("none");
  const sliderVal = signal(20);
  const videoSize = signal("0x0");
  let hiddenSink!: ViewRef;

  async function openInputDialog() {
    const res = await AlertDialog.show({
      title: "Rename",
      description: "Enter a new label",
      actions: [
        { id: "cancel", label: "Cancel", role: "cancel" },
        { id: "ok", label: "Confirm", role: "default" },
      ],
      input: {
        defaultValue: "seed",
        placeholder: "Label",
        selectTextOnFocus: true,
        required: true,
      },
    });
    dialogStatus.set(`${res.action ?? "none"}:${res.value ?? ""}`);
  }

  async function openDestructiveDialog() {
    const res = await AlertDialog.show({
      title: "Remove item",
      description: "Destructive action must not be auto-confirmed",
      actions: [
        { id: "delete", label: "Delete", role: "destructive" },
        { id: "cancel", label: "Cancel", role: "cancel" },
      ],
    });
    dialogStatus.set(`destructive:${res.action ?? "none"}`);
  }

  return (
    <NavStack state={stack} style={{ flex: 1 }}>
      {(route) =>
        route === "home" ? (
          <NavPage>
            <View style={{ flex: 1, padding: 20, paddingTop: 40, gap: 8, backgroundColor: "#ffffff" }}>
              {/* 1. Custom onTextInput + onCompositionChange on hidden pointerEvents="none" sink */}
              <View
                ref={hiddenSink}
                testID="ime-sink"
                focusable
                onFocus={() => hiddenSinkFocused.set(true)}
                onBlur={() => hiddenSinkFocused.set(false)}
                onTextInput={(e) => imeLog.set(`${imeLog()}${e.text}`)}
                onCompositionChange={(e) =>
                  composing.set(e.composing ? `composing:${e.text}` : "idle")
                }
                style={{ width: 1, height: 1, opacity: 0, pointerEvents: "none" }}
              />
              <View
                testID="focus-sink"
                onPress={() => hiddenSink.focus()}
                style={{ padding: 8, backgroundColor: "#eef2ff" }}
              >
                <Text>Focus Sink</Text>
              </View>
              <Text testID="ime-state">{`IME:${hiddenSinkFocused() ? "focused" : "blurred"}|${imeLog()}|${composing()}`}</Text>

              {/* 2. Ordinary Input for IME composition and surrogate-pair Backspace */}
              <Input
                testID="parity-input"
                value={inputText()}
                onChange={(e) => inputText.set(e.value)}
                onCompositionChange={(e) =>
                  inputComposing.set(e.composing ? e.text : "idle")
                }
                placeholder="Type here"
                style={{ height: 36, borderWidth: 1, borderColor: "#cbd5e1", paddingHorizontal: 8 }}
              />
              <Text testID="input-state">{`Input:${inputText()}|${inputComposing()}`}</Text>

              {/* 3. Gradient text with backgroundClip: "text" */}
              <Text
                testID="gradient-text"
                style={{
                  fontSize: 18,
                  fontWeight: "700",
                  color: "transparent",
                  backgroundImage: "linear-gradient(90deg, #2563eb, #db2777)",
                  backgroundClip: "text",
                }}
              >
                Gradient Heading
              </Text>

              {/* 4. Concave EvenOdd polygon clipPath hit testing */}
              <View testID="concave-box" style={{ width: 100, height: 100 }}>
                <View
                  testID="concave-bg"
                  onPress={() => clipHit.set("bg")}
                  style={{
                    position: "absolute",
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                    backgroundColor: "#cbd5e1",
                  }}
                />
                <View
                  testID="concave-shape"
                  onPress={() => clipHit.set("shape")}
                  style={{
                    flex: 1,
                    backgroundColor: "#10b981",
                    clipPath: "polygon(evenodd, 0% 0%, 50% 45%, 100% 0%, 100% 100%, 0% 100%)",
                  }}
                />
              </View>
              <Text testID="clip-result">{`Clip:${clipHit()}`}</Text>

              {/* 5. Slider drag */}
              <Slider
                testID="parity-slider"
                value={sliderVal()}
                min={0}
                max={100}
                step={5}
                onChange={({ value }) => {
                  if (typeof value === "number") sliderVal.set(value);
                }}
                style={{ width: 200, height: 32, justifyContent: "center" }}
                trackStyle={{ height: 32, justifyContent: "center" }}
                indicatorStyle={{ height: 6, backgroundColor: "#e2e8f0", borderRadius: 3 }}
                rangeStyle={{ height: 6, backgroundColor: "#2563eb", borderRadius: 3 }}
                thumbStyle={{ width: 20, height: 20, borderRadius: 10, backgroundColor: "#1d4ed8" }}
              />
              <Text testID="slider-result">{`Slider:${sliderVal()}`}</Text>

              {/* 6. Alert DialogInput + Destructive safety */}
              <View style={{ flexDirection: "row", gap: 8 }}>
                <View testID="open-input-dialog" onPress={openInputDialog} style={{ padding: 8, backgroundColor: "#dbeafe" }}>
                  <Text>Input Dialog</Text>
                </View>
                <View testID="open-destructive-dialog" onPress={openDestructiveDialog} style={{ padding: 8, backgroundColor: "#fee2e2" }}>
                  <Text>Destructive Dialog</Text>
                </View>
                <View testID="push-detail" onPress={() => stack.push("detail")} style={{ padding: 8, backgroundColor: "#dcfce7" }}>
                  <Text>Push Detail</Text>
                </View>
              </View>
              <Text testID="dialog-result">{`Dialog:${dialogStatus()}`}</Text>

              {/* 7. Video naturalSize */}
              <Video
                src="asset:/clip.mp4"
                muted
                paused
                onLoad={(e) => videoSize.set(`${e.size.width}x${e.size.height}`)}
                style={{ width: 64, height: 64 }}
              />
              <Text testID="video-size">{`Video:${videoSize()}`}</Text>
            </View>
          </NavPage>
        ) : (
          <NavPage>
            <View style={{ flex: 1, padding: 24, paddingTop: 48, gap: 12, backgroundColor: "#f8fafc" }}>
              <Text testID="detail-screen">Detail Page</Text>
              <Text testID="detail-modal-result">{`DetailModal:${detailModalState()}`}</Text>
              <View
                testID="open-detail-modal"
                onPress={() => {
                  detailModalState.set("open");
                  detailModal.set(true);
                }}
                style={{ padding: 10, backgroundColor: "#dbeafe" }}
              >
                <Text>Open Detail Modal</Text>
              </View>
              <View testID="pop-detail" onPress={() => stack.pop()} style={{ padding: 10, backgroundColor: "#e2e8f0" }}>
                <Text>Go Back</Text>
              </View>
              <Dialog
                testID="detail-modal"
                open={detailModal()}
                onOpenChange={({ open }) => {
                  detailModal.set(open);
                  if (!open) detailModalState.set("closed");
                }}
                style={{ padding: 20, backgroundColor: "#ffffff", borderRadius: 12 }}
                backdropStyle={{ backgroundColor: "rgba(0, 0, 0, 0.4)" }}
              >
                <Text>Detail Modal Body</Text>
              </Dialog>
            </View>
          </NavPage>
        )
      }
    </NavStack>
  );
}

mount(ParityApp);
