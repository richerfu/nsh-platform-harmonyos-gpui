import { mount, platform, signal, Text, View } from "nsh";
import { Window } from "nsh/desktop";

function Child() {
  return (
    <View style={{ flex: 1, backgroundColor: "#237058", padding: 40 }}>
      <Text style={{ fontSize: 24, color: "#ffffff" }}>Child window</Text>
    </View>
  );
}

function App() {
  const status = signal("Ready");
  function openChild() {
    const child = Window.open(Child, {
      id: "child",
      title: "NSH Child",
      defaultSize: { width: 360, height: 240 },
    });
    child.on("close", () => status.set("Closed"));
    status.set("Opened");
  }
  return (
    <View testID={platform.os === "linux" ? "desktop" : "mobile"} style={{ flex: 1, padding: 48 }}>
      <View onPress={openChild} style={{ padding: 16 }}><Text>Open</Text></View>
      <Text>{status()}</Text>
    </View>
  );
}

mount(App);
