import { mount, platform, signal, Text, View } from "nsh";

function Counter() {
  const count = signal(0);
  return (
    <View style={{ flex: 1, alignItems: "center", justifyContent: "center", backgroundColor: "#f5f4ee", gap: 20 }}>
      <Text style={{ fontSize: 16, color: "#46625e" }}>{platform.name}</Text>
      <Text style={{ fontSize: 72, fontWeight: "bold", color: "#123d36" }}>{count()}</Text>
      <View style={{ flexDirection: "row", gap: 12 }}>
        <View onPress={() => count.set(0)}
          style={{ paddingHorizontal: 24, paddingVertical: 14, borderRadius: 16, backgroundColor: "#dde7de" }}>
          <Text style={{ color: "#123d36", fontSize: 18 }}>Reset</Text>
        </View>
        <View onPress={() => count.update(n => n + 1)}
          style={{ paddingHorizontal: 32, paddingVertical: 14, borderRadius: 16, backgroundColor: "#176454" }}>
          <Text style={{ color: "#ffffff", fontSize: 18 }}>Add one</Text>
        </View>
      </View>
    </View>
  );
}

mount(Counter);
