import { BuilderNode, FrameNode } from "@ohos.arkui.node";
import { UIContext } from "@ohos.arkui.UIContext";
import {
  AsyncPluginBase, BridgeCallContext, BridgeContextRequirement, BridgeLifecycleEvent,
  BridgePluginHookContext, BridgeTypedValue, WindowManager
} from "@ohos-rs/ability";
import { NativeSpeech } from "../features/NativeSpeech";
import { NativeWebViews } from "../features/NativeWebViews";
import { NativeShare } from "../features/NativeShare";
import { NativeTray } from "../features/NativeTray";
import { getPlatformProviders } from "../providers/PlatformProviders";
import { moveToTrash } from "../providers/NativeTrash";
import {
  NshWebContext, SpeechDriver, SpeechReply, WebCommand, WebEventPayload, WebSettings, WebViewsDriver,
  TrayCommand, TrayDriver, NativeTrayHost, SystemRequest, SystemReply, ShareDriver
} from "../core/NshRuntimeTypes";
import native from "libnsh_platform_harmonyos_gpui.so";

interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
  left: number;
  top: number;
  w: number;
  h: number;
}

interface VideoProps {
  src?: string;
  poster?: string;
  paused: boolean;
  muted: boolean;
  repeat: boolean;
  controls: boolean;
  rate: number;
  interval: number;
  fit: string;
}

interface Message {
  kind: string;
  target: number;
  window: number;
  rect?: Rect;
  video?: VideoProps;
  seconds?: number;
  settings?: WebSettings;
  recreate?: boolean;
  command?: WebCommand;
  request?: SystemRequest;
  tray?: TrayCommand;
  text?: string;
  interim?: boolean;
}

interface Reply {
  data?: string;
  request?: number;
  key?: string;
  text?: string;
  time?: number;
  duration?: number;
  width?: number;
  height?: number;
  message?: string;
  phase?: string;
  error?: string;
}

function resource(uri?: string): string | Resource {
  if (uri && uri.startsWith("asset:/")) {
    return $rawfile(uri.substring(7));
  }
  return uri ?? "";
}

function resizeMode(fit: string): ImageFit {
  if (fit === "contain") return ImageFit.Contain;
  if (fit === "fill") return ImageFit.Fill;
  if (fit === "none") return ImageFit.None;
  if (fit === "scale-down") return ImageFit.ScaleDown;
  return ImageFit.Cover;
}

@Observed
class Player {
  props: VideoProps;
  controller: VideoController = new VideoController();
  duration: number = 0;
  previous: number = -1;
  seek?: number;
  live: boolean = true;
  emit: (phase: string, data: Reply) => void;

  constructor(props: VideoProps, emit: (phase: string, data: Reply) => void) {
    this.props = props;
    this.emit = emit;
  }

  update(next: VideoProps): void {
    const changed = this.props.paused !== next.paused;
    this.props = next;
    if (changed && this.duration > 0) {
      if (next.paused) this.controller.pause();
      else this.controller.start();
    }
  }

  seekTo(seconds: number): void {
    if (this.duration > 0) this.controller.setCurrentTime(seconds);
    else this.seek = seconds;
  }
}

@Component
struct NativeVideo {
  @ObjectLink player: Player;

  build() {
    Video({
      src: resource(this.player.props.src),
      previewUri: resource(this.player.props.poster),
      currentProgressRate: this.player.props.rate,
      controller: this.player.controller,
    })
      .width("100%")
      .height("100%")
      .objectFit(resizeMode(this.player.props.fit))
      .controls(this.player.props.controls)
      .loop(this.player.props.repeat)
      .muted(this.player.props.muted)
      .onPrepared((info) => {
        if (!this.player.live || !info) return;
        this.player.duration = info.duration;
        if (this.player.seek !== undefined) this.player.seekTo(this.player.seek);
        this.player.emit("prepared", { duration: info.duration });
        if (!this.player.props.paused) this.player.controller.start();
      })
      .onUpdate((info) => {
        if (!this.player.live || !info) return;
        if (this.player.previous < 0 || info.time < this.player.previous ||
          (info.time - this.player.previous) * 1000 >= this.player.props.interval) {
          this.player.previous = info.time;
          this.player.emit("progress", { time: info.time, duration: this.player.duration });
        }
      })
      .onFinish(() => {
        if (this.player.live) this.player.emit("ended", {});
      })
      .onError(() => {
        if (this.player.live) this.player.emit("error", { message: "Native video playback failed" });
      })
  }
}

interface PlayerParams {
  player: Player;
}

@Builder
function buildVideo(params: PlayerParams) {
  NativeVideo({ player: params.player })
}

// The clip follows the visible intersection. Its child keeps the full
// document size so scrolling does not resize the web page or video.
class Slot {
  windowId: number;
  root: FrameNode;
  ui: UIContext;
  clip: FrameNode;
  box: FrameNode;
  content: FrameNode | null = null;
  builder?: BuilderNode<[PlayerParams]>;
  player?: Player;

  constructor(windowId: number, root: FrameNode, ui: UIContext) {
    this.windowId = windowId;
    this.root = root;
    this.ui = ui;
    this.clip = new FrameNode(ui);
    this.box = new FrameNode(ui);
    this.clip.commonAttribute.clip(true);
    this.clip.appendChild(this.box);
    this.root.appendChild(this.clip);
  }

  layout(rect?: Rect): void {
    if (!rect) {
      this.clip.commonAttribute.visibility(Visibility.Hidden);
      return;
    }
    this.clip.commonAttribute.position({ x: rect.left, y: rect.top }).width(rect.w).height(rect.h)
      .visibility(Visibility.Visible);
    this.box.commonAttribute.position({ x: rect.x - rect.left, y: rect.y - rect.top })
      .width(rect.width).height(rect.height);
  }

  attach(node: FrameNode | null): void {
    if (this.content) this.box.removeChild(this.content);
    this.content = node;
    if (node) this.box.appendChild(node);
  }

  video(props: VideoProps, emit: (phase: string, data: Reply) => void): void {
    if (this.player && this.player.props.src === props.src) {
      this.player.update(props);
      return;
    }
    this.clearVideo();
    if (!props.src) return;
    emit("video-start", {});
    this.player = new Player(props, emit);
    this.builder = new BuilderNode<[PlayerParams]>(this.ui);
    this.builder.build(wrapBuilder(buildVideo), { player: this.player }, { nestingBuilderSupported: true });
    this.attach(this.builder.getFrameNode());
  }

  clearVideo(): void {
    if (!this.player) return;
    this.player.live = false;
    this.attach(null);
    this.builder?.dispose();
    this.player = undefined;
    this.builder = undefined;
  }

  close(): void {
    this.clearVideo();
    this.attach(null);
    this.root.removeChild(this.clip);
    this.clip.removeChild(this.box);
    this.box.dispose();
    this.clip.dispose();
  }
}

export class NativeHost extends AsyncPluginBase implements NshWebContext {
  readonly id: string = "nsh.native";
  readonly requires: BridgeContextRequirement[] = [];
  private session: number = 0;
  private windows: WindowManager = WindowManager.getInstance();
  private slots: Map<number, Slot> = new Map();
  private web?: WebViewsDriver;
  private speech?: SpeechDriver;
  private share?: ShareDriver;
  private tray?: TrayDriver;
  private trayTarget: number = 0;
  private ready: boolean = false;
  private queued: Message[] = [];

  onInstall(context: BridgePluginHookContext): void {
    this.web = new NativeWebViews();
    this.share = new NativeShare();
    const trayHost: NativeTrayHost = {
      isClosed: (): boolean => this.session === 0,
      isMainParked: (): boolean => false,
      showMainWindow: (): void => { this.getContext().getWindow().showWindow(); },
      onRightMenuWillSelect: (): void => {},
      runForTrayRemoval: async (remove: (retry: boolean) => Promise<void>): Promise<void> => remove(false),
      emit: (_kind: string, payload: string): void => {
        native.gpuiEvent(this.session, this.trayTarget, "tray", payload);
      }
    };
    this.tray = new NativeTray(context.abilityContext, trayHost);
    this.speech = new NativeSpeech(context.abilityContext);
    this.session = native.gpuiConnect((raw: string): void => {
      if (this.session === 0) return;
      const msg = JSON.parse(raw) as Message;
      if (this.ready) this.dispatch(msg);
      else this.queued.push(msg);
    }, this.speech !== undefined && getPlatformProviders().speech.isAvailable(), this.web !== undefined);
  }

  onLifecycle(event: BridgeLifecycleEvent, _context: BridgePluginHookContext): void {
    if (event.kind === "ui-context-ready") {
      this.ready = true;
      native.gpuiWindows(this.session, this.windows.getAllWindowIds());
      this.queued.splice(0).forEach((msg: Message): void => this.dispatch(msg));
    } else if (event.kind === "ui-context-destroy") {
      this.ready = false;
      this.clear();
    }
  }

  async invokeAsync(_action: string, _request: BridgeTypedValue,
    _context: BridgeCallContext): Promise<BridgeTypedValue> {
    throw new Error("NSH sends native commands through gpuiConnect");
  }

  onDispose(_context: BridgePluginHookContext): void {
    native.gpuiDisconnect(this.session);
    this.session = 0;
    this.speech?.close();
    this.share?.close();
    this.tray?.removeSync();
    this.clear();
    this.queued = [];
  }

  private clear(): void {
    this.web?.dispose(this);
    this.slots.forEach((slot: Slot): void => slot.close());
    this.slots.clear();
  }

  isActive(): boolean {
    return this.session !== 0 && this.ready;
  }

  getUIContext(): UIContext {
    return this.getContext().getUIContext();
  }

  getWindowUIContext(id: number): UIContext | undefined {
    return id === 0 ? this.getUIContext() : this.windows.getUIContext(id);
  }

  attachNativeNode(id: number, node: FrameNode | null): boolean {
    const slot = this.slots.get(id);
    if (!slot) return false;
    slot.attach(node);
    return true;
  }

  retireNativeNode(id: number): boolean {
    this.slots.get(id)?.attach(null);
    return true;
  }

  webControllerAttached(id: number, _tag: string): boolean {
    return this.slots.has(id);
  }

  webNavigate(id: number, url: string): boolean {
    return !native.gpuiAllow(this.session, id, "navigate", url);
  }

  webDownloadAllowed(_id: number, _url: string): boolean {
    return false;
  }

  webMediaAllowed(id: number, kind: string): boolean {
    return native.gpuiAllow(this.session, id, kind, "");
  }

  webEvent(event: WebEventPayload): boolean {
    if (!this.isActive()) return false;
    native.gpuiEvent(this.session, event.targetId, event.phase, JSON.stringify(event));
    return true;
  }

  private emit(id: number, phase: string, reply: Reply): void {
    native.gpuiEvent(this.session, id, phase, JSON.stringify(reply));
  }

  webScriptResult(id: number, request: number, text?: string): void {
    this.emit(id, "script", { request, text });
  }

  webEvaluation(id: number, key: string, text: string): void {
    this.emit(id, "eval", { key, text });
  }

  webMessage(id: number, data: string): void {
    this.emit(id, "message", { data });
  }

  private async service(id: number, request: SystemRequest): Promise<void> {
    const session = this.session;
    const context = this.getContext().abilityContext;
    let reply: SystemReply;
    try {
      if (request.op === "share" && this.share) {
        reply = await this.share.show(context, id, request, (): boolean => this.session === session);
      } else if (request.op === "file-move-to-trash") {
        reply = { uri: await moveToTrash(context, request.uri ?? "") };
      } else {
        reply = { error: "Service unavailable" };
      }
    } catch (err) {
      reply = { error: String(err) };
    }
    native.gpuiEvent(session, id, "service", JSON.stringify(reply));
  }

  private dispatch(msg: Message): void {
    const id = msg.target;
    try {
      if (msg.kind === "windows") {
        native.gpuiWindows(this.session, this.windows.getAllWindowIds());
      } else if (msg.request) {
        this.service(id, msg.request);
      } else if (msg.kind === "tray") {
        this.trayTarget = id;
        if (msg.tray) this.tray?.enqueueSet(msg.tray);
        else this.tray?.enqueueRemove();
      } else if (msg.kind === "speech-start") {
        if (!this.speech) {
          this.emit(id, "speech", { phase: "end", error: "unavailable" });
          return;
        }
        this.speech.start(id, msg.text ?? undefined, msg.interim ?? false, (event: SpeechReply): void => {
          native.gpuiEvent(this.session, id, "speech", JSON.stringify(event));
        }).catch((): void => this.emit(id, "speech", { phase: "end", error: "failed" }));
      } else if (msg.kind === "speech-stop" || msg.kind === "speech-abort") {
        this.speech?.stop(id, msg.kind === "speech-abort");
      } else if (msg.kind === "layout") {
        let slot = this.slots.get(id);
        if (!slot) {
          const root = msg.window === 0 ? this.getContext().getRootFrameNode() :
            this.windows.getComponentRoot(msg.window);
          const ui = this.getWindowUIContext(msg.window);
          if (!root || !ui) throw new Error("Missing native window attachment");
          slot = new Slot(msg.window, root, ui);
          this.slots.set(id, slot);
        }
        slot.layout(msg.rect);
      } else if (msg.kind === "remove") {
        this.web?.remove([id], this);
        this.slots.get(id)?.close();
        this.slots.delete(id);
      } else if (msg.kind === "clear") {
        this.web?.remove([id], this);
      } else if (msg.settings) {
        if (msg.recreate) this.web?.remove([id], this);
        msg.settings.windowId = this.slots.get(id)?.windowId;
        this.web?.update([msg.settings], [], this);
      } else if (msg.command) {
        this.web?.update([], [msg.command], this);
      } else if (msg.video) {
        this.slots.get(id)?.video(msg.video, (phase: string, data: Reply): void => this.emit(id, phase, data));
      } else if (msg.kind === "seek") {
        this.slots.get(id)?.player?.seekTo(msg.seconds ?? 0);
      }
    } catch (err) {
      console.error("[NSH] " + msg.kind + " failed " + String(err));
      this.emit(id, "error", { message: String(err) });
    }
  }
}
