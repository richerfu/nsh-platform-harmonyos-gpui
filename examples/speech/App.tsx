import { mount, signal, Text, View } from "nsh";
import { Speech, type SpeechSession } from "nsh-extra";

function Dictation() {
  const status = signal("Ready");
  const transcript = signal("");
  let session: SpeechSession | undefined;
  function toggle() {
    if (session && !session.ended) {
      session.stop();
      return;
    }
    status.set("Starting");
    session = Speech.start({ lang: "zh-CN" });
    session.on("start", () => status.set("Listening"));
    session.on("result", ({ text }) => transcript.set(text));
    session.on("end", ({ error }) => status.set(error || "Done"));
  }
  return (
    <View style={{ flex: 1, padding: 44, gap: 14 }}>
      <View role="button" onPress={toggle} style={{ padding: 16 }}>
        <Text>Start / stop dictation</Text>
      </View>
      <Text>{status()}</Text>
      <Text>{transcript()}</Text>
    </View>
  );
}

mount(Dictation);
