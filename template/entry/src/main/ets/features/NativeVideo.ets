import { common } from "@kit.AbilityKit";
import { BusinessError } from "@kit.BasicServicesKit";
import { fileIo as fs, fileUri } from "@kit.CoreFileKit";
import media from "@ohos.multimedia.media";

export interface VideoProps {
  src?: string;
  poster?: string;
  paused: boolean;
  muted: boolean;
  volume: number;
  repeat: boolean;
  controls: boolean;
  rate: number;
  interval: number;
  fit: string;
}

export interface VideoReply {
  time?: number;
  duration?: number;
  width?: number;
  height?: number;
  buffering?: boolean;
  message?: string;
  code?: number;
  url?: string;
}

function mapPlaybackSpeed(rate: number): media.PlaybackSpeed {
  if (!Number.isFinite(rate) || rate <= 0) {
    return media.PlaybackSpeed.SPEED_FORWARD_1_00_X;
  }
  if (rate <= 0.625) {
    return media.PlaybackSpeed.SPEED_FORWARD_0_50_X;
  }
  if (rate <= 0.875) {
    return media.PlaybackSpeed.SPEED_FORWARD_0_75_X;
  }
  if (rate <= 1.125) {
    return media.PlaybackSpeed.SPEED_FORWARD_1_00_X;
  }
  if (rate <= 1.375) {
    return media.PlaybackSpeed.SPEED_FORWARD_1_25_X;
  }
  if (rate <= 1.625) {
    return media.PlaybackSpeed.SPEED_FORWARD_1_50_X;
  }
  if (rate <= 1.875) {
    return media.PlaybackSpeed.SPEED_FORWARD_1_75_X;
  }
  return media.PlaybackSpeed.SPEED_FORWARD_2_00_X;
}

function effectiveVolume(props: VideoProps): number {
  if (props.muted) {
    return 0;
  }
  const v = Number.isFinite(props.volume) ? props.volume : 1;
  return Math.max(0, Math.min(1, v));
}

function localFilePath(src: string): string | undefined {
  if (src.startsWith("file://")) {
    try {
      return new fileUri.FileUri(src).path;
    } catch {
      const rest = src.slice(7);
      try {
        return decodeURIComponent(rest);
      } catch {
        return rest;
      }
    }
  }
  if (src.startsWith("/")) {
    return src;
  }
  return undefined;
}

function formatVideoTime(sec: number): string {
  const clamped = Number.isFinite(sec) && sec > 0 ? Math.floor(sec) : 0;
  const mins = Math.floor(clamped / 60);
  const rem = clamped % 60;
  const secStr = rem < 10 ? `0${rem}` : `${rem}`;
  return `${mins}:${secStr}`;
}

class VideoSurfaceController extends XComponentController {
  private readonly owner: AvVideoPlayer;

  constructor(owner: AvVideoPlayer) {
    super();
    this.owner = owner;
  }

  onSurfaceCreated(surfaceId: string): void {
    this.owner.attachSurface(surfaceId);
  }

  onSurfaceDestroyed(surfaceId: string): void {
    this.owner.detachSurface(surfaceId);
  }
}

@Observed
export class AvVideoPlayer {
  readonly id: string;
  props: VideoProps;
  readonly controller: XComponentController;
  naturalWidth: number = 0;
  naturalHeight: number = 0;
  hasRenderedFrame: boolean = false;
  fullscreen: boolean = false;
  onFullscreen?: (active: boolean) => void;
  uiPlaying: boolean = false;
  uiCurrentSec: number = 0;
  uiDurationSec: number = 0;
  private readonly abilityContext: common.UIAbilityContext;
  private readonly emit: (phase: string, data: VideoReply) => void;
  private avPlayer?: media.AVPlayer;
  private surfaceId?: string;
  private prepared: boolean = false;
  private completed: boolean = false;
  private surfaceLost: boolean = false;
  private durationSec: number = 0;
  private lastProgressSec: number = -1;
  private pendingSeekSec?: number;
  private recoverySeekSec?: number;
  private controlPausedOverride?: boolean;
  private appliedRate: number = 1.0;
  private openedFile?: fs.File;
  private openedRawPath?: string;
  private generation: number = 0;
  private live: boolean = true;

  constructor(
    id: number,
    props: VideoProps,
    abilityContext: common.UIAbilityContext,
    emit: (phase: string, data: VideoReply) => void,
  ) {
    this.id = `nsh-video-${id}`;
    this.props = props;
    this.abilityContext = abilityContext;
    this.emit = emit;
    this.controller = new VideoSurfaceController(this);
  }

  posterUrl(): string {
    const poster = this.props.poster;
    if (!poster || poster.length === 0) {
      return "";
    }
    if (poster.startsWith("asset:/")) {
      const path = poster.substring(7);
      return `resource://rawfile/${path}`;
    }
    return poster;
  }

  private isWantPaused(): boolean {
    if (this.props.rate === 0) {
      return true;
    }
    if (this.controlPausedOverride !== undefined) {
      return this.controlPausedOverride;
    }
    return this.props.paused;
  }

  togglePlayPause(): void {
    if (!this.live) {
      return;
    }
    const nextPaused = this.uiPlaying;
    this.controlPausedOverride = nextPaused;
    this.applyPlaybackProps(!nextPaused);
  }

  attachSurface(surfaceId: string): void {
    if (!this.live) {
      return;
    }
    const prevSurface = this.surfaceId;
    this.surfaceId = surfaceId;
    if (this.avPlayer) {
      if (!this.prepared) {
        try {
          this.avPlayer.surfaceId = surfaceId;
        } catch {}
        return;
      }
      if (prevSurface !== surfaceId) {
        // Surface was replaced while prepared: capture position and recreate
        // the player cleanly on the new XComponent surface.
        this.captureRecoveryPosition();
        this.startLoad(true);
      }
      return;
    }
    this.startLoad(this.surfaceLost);
  }

  detachSurface(surfaceId?: string): void {
    if (surfaceId !== undefined && this.surfaceId !== undefined && this.surfaceId !== surfaceId) {
      return;
    }
    this.surfaceId = undefined;
    if (this.avPlayer) {
      this.captureRecoveryPosition();
      this.surfaceLost = true;
      this.generation++;
      this.releaseCurrentPlayer();
    }
  }

  private captureRecoveryPosition(): void {
    let pos = this.lastProgressSec >= 0 ? this.lastProgressSec : undefined;
    if (this.avPlayer && this.prepared) {
      try {
        const ms = this.avPlayer.currentTime;
        if (typeof ms === "number" && Number.isFinite(ms) && ms >= 0) {
          pos = ms / 1000;
        }
      } catch {}
    }
    if (pos !== undefined && pos > 0) {
      this.recoverySeekSec = pos;
    }
  }

  update(next: VideoProps): void {
    if (!this.live) {
      return;
    }
    const prev = this.props;
    this.props = next;
    if (prev.paused !== next.paused) {
      this.controlPausedOverride = undefined;
    }
    if (prev.src !== next.src) {
      this.controlPausedOverride = undefined;
      this.startLoad(false);
      return;
    }
    const explicitPlay = prev.paused && !next.paused;
    this.applyPlaybackProps(explicitPlay);
  }

  seekTo(seconds: number): void {
    if (!this.live || !Number.isFinite(seconds)) {
      return;
    }
    const target = Math.max(0, seconds);
    this.completed = false;
    this.uiCurrentSec = target;
    if (this.prepared && this.avPlayer) {
      this.pendingSeekSec = undefined;
      this.recoverySeekSec = undefined;
      try {
        const ms = Math.round(target * 1000);
        this.avPlayer.seek(ms, media.SeekMode.SEEK_CLOSEST);
      } catch {}
    } else {
      this.pendingSeekSec = target;
    }
  }

  dispose(): void {
    this.live = false;
    this.generation++;
    this.releaseCurrentPlayer();
  }

  private releaseSourceHandles(): void {
    if (this.openedFile !== undefined) {
      const f = this.openedFile;
      this.openedFile = undefined;
      try {
        fs.closeSync(f);
      } catch {}
    }
    if (this.openedRawPath !== undefined) {
      const raw = this.openedRawPath;
      this.openedRawPath = undefined;
      try {
        this.abilityContext.resourceManager.closeRawFdSync(raw);
      } catch {}
    }
  }

  private releaseCurrentPlayer(): void {
    this.prepared = false;
    this.uiPlaying = false;
    this.durationSec = 0;
    this.lastProgressSec = -1;
    const player = this.avPlayer;
    this.avPlayer = undefined;
    if (player) {
      try {
        player.off("stateChange");
        player.off("error");
        player.off("timeUpdate");
        player.off("videoSizeChange");
        player.off("bufferingUpdate");
        player.off("seekDone");
        player.off("startRenderFrame");
      } catch {}
      player.release().catch((): void => {});
    }
    this.releaseSourceHandles();
  }

  private failLoad(gen: number, src: string, error: Object): void {
    if (!this.live || gen !== this.generation) {
      return;
    }
    const be = error as BusinessError;
    const message = be?.message ?? String(error);
    const code = typeof be?.code === "number" ? be.code : -1;
    this.generation++;
    this.releaseCurrentPlayer();
    this.emit("error", { message, code, url: src });
  }

  private startLoad(recovering: boolean): void {
    const gen = ++this.generation;
    this.releaseCurrentPlayer();
    if (!recovering) {
      this.pendingSeekSec = undefined;
      this.recoverySeekSec = undefined;
      this.naturalWidth = 0;
      this.naturalHeight = 0;
      this.completed = false;
      this.hasRenderedFrame = false;
      this.uiCurrentSec = 0;
      this.uiDurationSec = 0;
    }
    this.surfaceLost = false;
    const src = this.props.src;
    if (!this.live || !src || !this.surfaceId) {
      return;
    }
    if (!recovering) {
      this.emit("video-start", {});
    }
    media
      .createAVPlayer()
      .then((player: media.AVPlayer): void => {
        if (!this.live || gen !== this.generation) {
          player.release().catch((): void => {});
          return;
        }
        this.avPlayer = player;
        this.bindPlayerEvents(player, gen, src, recovering);
        this.setSource(player, gen, src);
      })
      .catch((error: Object): void => {
        this.failLoad(gen, src, error);
      });
  }

  private setSource(player: media.AVPlayer, gen: number, src: string): void {
    try {
      if (src.startsWith("asset:/")) {
        const rawPath = src.substring(7);
        const rawFd = this.abilityContext.resourceManager.getRawFdSync(rawPath);
        this.openedRawPath = rawPath;
        player.fdSrc = {
          fd: rawFd.fd,
          offset: rawFd.offset,
          length: rawFd.length,
        };
        return;
      }
      const filePath = localFilePath(src);
      if (filePath !== undefined) {
        const file = fs.openSync(filePath, fs.OpenMode.READ_ONLY);
        this.openedFile = file;
        player.url = `fd://${file.fd}`;
        return;
      }
      player.url = src;
    } catch (error) {
      this.failLoad(gen, src, error);
    }
  }

  private bindPlayerEvents(
    player: media.AVPlayer,
    gen: number,
    src: string,
    recovering: boolean,
  ): void {
    player.on("stateChange", (state: string): void => {
      if (!this.live || gen !== this.generation || this.avPlayer !== player) {
        return;
      }
      if (state === "initialized") {
        if (this.surfaceId) {
          player.surfaceId = this.surfaceId;
        }
        player.prepare().catch((error: Object): void => {
          this.failLoad(gen, src, error);
        });
      } else if (state === "prepared") {
        this.prepared = true;
        this.durationSec = player.duration > 0 ? player.duration / 1000 : 0;
        this.uiDurationSec = this.durationSec;
        if (player.width > 0 && player.height > 0) {
          this.naturalWidth = player.width;
          this.naturalHeight = player.height;
        }
        this.appliedRate = 1.0;
        const seekTarget = this.pendingSeekSec ?? this.recoverySeekSec;
        this.pendingSeekSec = undefined;
        this.recoverySeekSec = undefined;
        if (seekTarget !== undefined && seekTarget > 0) {
          try {
            player.seek(Math.round(seekTarget * 1000), media.SeekMode.SEEK_CLOSEST);
          } catch {}
        }
        if (!recovering) {
          this.emit("prepared", {
            duration: this.durationSec,
            width: this.naturalWidth,
            height: this.naturalHeight,
          });
        }
        this.applyPlaybackProps(false);
      } else if (state === "playing") {
        this.completed = false;
        this.hasRenderedFrame = true;
        this.uiPlaying = true;
        if (this.isWantPaused()) {
          player.pause().catch((): void => {});
        }
      } else if (state === "paused") {
        this.uiPlaying = false;
        if (!this.isWantPaused() && !this.completed) {
          player.play().catch((): void => {});
        }
      } else if (state === "completed") {
        this.completed = true;
        this.uiPlaying = false;
        if (!this.props.repeat) {
          this.emit("ended", {});
        }
      }
    });

    try {
      player.on("startRenderFrame", (): void => {
        if (this.live && gen === this.generation) {
          this.hasRenderedFrame = true;
        }
      });
    } catch {}

    player.on("videoSizeChange", (width: number, height: number): void => {
      if (!this.live || gen !== this.generation) {
        return;
      }
      if (width > 0 && height > 0) {
        this.naturalWidth = width;
        this.naturalHeight = height;
      }
    });

    player.on("timeUpdate", (timeMs: number): void => {
      if (!this.live || gen !== this.generation || !this.prepared) {
        return;
      }
      const sec = Math.max(0, timeMs / 1000);
      this.uiCurrentSec = sec;
      const intervalMs = Math.max(16, this.props.interval || 250);
      if (
        this.lastProgressSec < 0 ||
        sec < this.lastProgressSec ||
        (sec - this.lastProgressSec) * 1000 >= intervalMs
      ) {
        this.lastProgressSec = sec;
        this.emit("progress", { time: sec, duration: this.durationSec });
      }
    });

    player.on("seekDone", (timeMs: number): void => {
      if (!this.live || gen !== this.generation || !this.prepared) {
        return;
      }
      const sec = Math.max(0, timeMs / 1000);
      this.lastProgressSec = sec;
      this.uiCurrentSec = sec;
      this.emit("progress", { time: sec, duration: this.durationSec });
    });

    player.on("bufferingUpdate", (infoType: media.BufferingInfoType, _value: number): void => {
      if (!this.live || gen !== this.generation) {
        return;
      }
      if (infoType === media.BufferingInfoType.BUFFERING_START) {
        this.emit("buffer", { buffering: true });
      } else if (infoType === media.BufferingInfoType.BUFFERING_END) {
        this.emit("buffer", { buffering: false });
      }
    });

    player.on("error", (err: BusinessError): void => {
      this.failLoad(gen, src, err);
    });
  }

  private applyPlaybackProps(explicitPlayRequest: boolean): void {
    const player = this.avPlayer;
    if (!player || !this.prepared) {
      return;
    }
    try {
      player.setVolume(effectiveVolume(this.props));
    } catch {}
    try {
      player.loop = this.props.repeat;
    } catch {}
    const rate = this.props.rate;
    if (Number.isFinite(rate) && rate > 0 && Math.abs(rate - this.appliedRate) > 1e-3) {
      try {
        player.setSpeed(mapPlaybackSpeed(rate));
        this.appliedRate = rate;
      } catch {}
    }
    const wantPaused = this.isWantPaused();
    const state = player.state;
    if (wantPaused) {
      if (state === "playing") {
        player.pause().catch((): void => {});
      }
      return;
    }
    if (this.completed && !this.props.repeat && !explicitPlayRequest) {
      return;
    }
    if (state === "prepared" || state === "paused" || state === "completed") {
      this.completed = false;
      player.play().catch((): void => {});
    }
  }
}

export interface VideoParams {
  player: AvVideoPlayer;
}

@Component
struct NativeVideoSurface {
  @ObjectLink player: AvVideoPlayer;
  @State boxW: number = 0;
  @State boxH: number = 0;

  private posterObjectFit(): ImageFit {
    switch (this.player.props.fit) {
      case "contain":
        return ImageFit.Contain;
      case "fill":
        return ImageFit.Fill;
      case "none":
        return ImageFit.None;
      case "scale-down":
        return ImageFit.ScaleDown;
      default:
        return ImageFit.Cover;
    }
  }

  private surfaceWidth(): Length {
    const vw = this.player.naturalWidth;
    const vh = this.player.naturalHeight;
    if (vw <= 0 || vh <= 0 || this.boxW <= 0 || this.boxH <= 0 || (!this.player.fullscreen && this.player.props.fit === "fill")) {
      return "100%";
    }
    const fit = this.player.fullscreen ? "contain" : this.player.props.fit;
    if (fit === "none") {
      return vw;
    }
    const scaleX = this.boxW / vw;
    const scaleY = this.boxH / vh;
    let scale = Math.max(scaleX, scaleY);
    if (fit === "contain") {
      scale = Math.min(scaleX, scaleY);
    } else if (fit === "scale-down") {
      scale = Math.min(1, Math.min(scaleX, scaleY));
    }
    return Math.max(1, vw * scale);
  }

  private surfaceHeight(): Length {
    const vw = this.player.naturalWidth;
    const vh = this.player.naturalHeight;
    if (vw <= 0 || vh <= 0 || this.boxW <= 0 || this.boxH <= 0 || (!this.player.fullscreen && this.player.props.fit === "fill")) {
      return "100%";
    }
    const fit = this.player.fullscreen ? "contain" : this.player.props.fit;
    if (fit === "none") {
      return vh;
    }
    const scaleX = this.boxW / vw;
    const scaleY = this.boxH / vh;
    let scale = Math.max(scaleX, scaleY);
    if (fit === "contain") {
      scale = Math.min(scaleX, scaleY);
    } else if (fit === "scale-down") {
      scale = Math.min(1, Math.min(scaleX, scaleY));
    }
    return Math.max(1, vh * scale);
  }

  build() {
    Stack({ alignContent: Alignment.Bottom }) {
      Stack({ alignContent: Alignment.Center }) {
        XComponent({
          id: this.player.id,
          type: XComponentType.SURFACE,
          controller: this.player.controller,
        })
          .width(this.surfaceWidth())
          .height(this.surfaceHeight());

        if (!this.player.hasRenderedFrame && this.player.posterUrl().length > 0) {
          Image(this.player.posterUrl())
            .width("100%")
            .height("100%")
            .objectFit(this.posterObjectFit());
        }
      }
      .width("100%")
      .height("100%");

      if (this.player.props.controls) {
        Row({ space: 8 }) {
          Button(this.player.uiPlaying ? "Pause" : "Play")
            .type(ButtonType.Capsule)
            .height(28)
            .fontSize(12)
            .fontColor(Color.White)
            .backgroundColor("#88000000")
            .onClick((): void => {
              this.player.togglePlayPause();
            });
          Slider({
            value: Math.min(this.player.uiCurrentSec, Math.max(this.player.uiDurationSec, 1)),
            min: 0,
            max: Math.max(this.player.uiDurationSec, 1),
            step: 0.25,
          })
            .layoutWeight(1)
            .trackColor("#66FFFFFF")
            .selectedColor(Color.White)
            .onChange((value: number, mode: SliderChangeMode): void => {
              if (mode === SliderChangeMode.End || mode === SliderChangeMode.Click) {
                this.player.seekTo(value);
              }
            });
          Text(
            `${formatVideoTime(this.player.uiCurrentSec)} / ${formatVideoTime(this.player.uiDurationSec)}`,
          )
            .fontSize(11)
            .fontColor(Color.White);
          Button(this.player.fullscreen ? "Exit" : "Full")
            .height(28)
            .fontSize(12)
            .fontColor(Color.White)
            .backgroundColor("#88000000")
            .onClick((): void => this.player.onFullscreen?.(!this.player.fullscreen));
        }
        .width("100%")
        .padding({ left: 10, right: 10, top: 6, bottom: 6 })
        .backgroundColor("#66000000")
        .alignItems(VerticalAlign.Center);
      }
    }
    .width("100%")
    .height("100%")
    .clip(true)
    .backgroundColor(Color.Black)
    .onAreaChange((_old: Area, next: Area): void => {
      const w = typeof next.width === "number" ? next.width : 0;
      const h = typeof next.height === "number" ? next.height : 0;
      if (w > 0 && h > 0) {
        this.boxW = w;
        this.boxH = h;
      }
    });
  }
}

@Builder
export function buildNativeVideo(params: VideoParams) {
  NativeVideoSurface({ player: params.player });
}
