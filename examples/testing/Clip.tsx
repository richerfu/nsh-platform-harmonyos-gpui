import { mount, signal, Text, View } from "nsh";

function Clip() {
  const hit = signal("none");
  return (
    <View style={{ flex: 1, padding: 48 }}>
      <View testID="square" style={{ width: 120, height: 120 }}>
        <View testID="background" onPress={() => hit.set("square")}
          style={{ position: "absolute", left: 0, top: 0, right: 0, bottom: 0, backgroundColor: "#2563eb" }} />
        <View testID="triangle" onPress={() => hit.set("triangle")}
          style={{ flex: 1, backgroundColor: "#f97316", clipPath: "polygon(0 0, 100% 0, 0 100%)" }} />
      </View>
      <View testID="result"><Text>{`Hit: ${hit()}`}</Text></View>
      <Text>Outside the result</Text>
    </View>
  );
}

mount(Clip);
