// Silent decoder fixture, generated with ffmpeg -f lavfi -i testsrc2=duration=3:size=64x64:rate=10
// -an -c:v libx264 -profile:v baseline -pix_fmt yuv420p -movflags +faststart clip.mp4
import { mount, signal, Text, Video, type VideoRef, View } from "nsh";

function Player() {
  let video!: VideoRef;
  const paused = signal(true);
  const loaded = signal(false);
  const progress = signal(false);
  const ended = signal(false);
  const failure = signal("");
  return (
    <View style={{ flex: 1, padding: 40 }}>
      <Video
        ref={video}
        src="asset:/clip.mp4"
        muted
        paused={paused()}
        onLoad={(e) => loaded.set(e.duration > 0)}
        onProgress={(e) => { if (e.currentTime >= 1) progress.set(true); }}
        onEnd={() => ended.set(true)}
        onError={(e) => failure.set(e.message)}
        style={{ width: 240, height: 160 }}
      />
      <Text>{loaded() ? "Loaded" : "Loading"}</Text>
      <View
        onPress={() => {
          video.seek(1);
          paused.set(false);
        }}
        style={{ padding: 16 }}
      >
        <Text>Play</Text>
      </View>
      <Text>{progress() ? "Playing" : "Waiting"}</Text>
      <Text>{ended() ? "Ended" : "Active"}</Text>
      <Text>{failure()}</Text>
    </View>
  );
}

mount(Player);
