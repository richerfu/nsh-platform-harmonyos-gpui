import display from "@ohos.display";
import { NativeTabBar, TabBarContext, TabSvgIcon } from "../core/NativeTabBar";
import { NativeMenuButton, NativeContextMenu } from "../core/NativeMobileMenus";
import { ExtraServices, ExtraCommand } from "../core/ExtraServices";
import accessibility from "@ohos.accessibility";
import { Configuration } from "@ohos.app.ability.Configuration";
import wantConstant from "@ohos.app.ability.wantConstant";
import i18n from "@ohos.i18n";
import window from "@ohos.window";
import { common, Want } from "@kit.AbilityKit";
import { deviceInfo } from "@kit.BasicServicesKit";
import { fileIo as fs, fileUri } from "@kit.CoreFileKit";
import { BuilderNode, FrameNode } from "@ohos.arkui.node";
import { UIContext } from "@ohos.arkui.UIContext";
import {
  AsyncPluginBase,
  BridgeCallContext,
  BridgeContextRequirement,
  BridgeLifecycleEvent,
  BridgePluginHookContext,
  BridgeTypedValue,
  WindowManager,
} from "@ohos-rs/ability";
import { NativeClipboard } from "../features/NativeClipboard";
import { NativeNotifications } from "../features/NativeNotifications";
import {
  openFileDialog,
  pickFiles,
  pickImages,
  saveFileDialog,
} from "../features/NativePicker";
import { NativeShare } from "../features/NativeShare";
import { NativeSpeech } from "../features/NativeSpeech";
import { NativeTray } from "../features/NativeTray";
import {
  AvVideoPlayer,
  buildNativeVideo,
  VideoParams,
  VideoProps,
  VideoReply,
} from "../features/NativeVideo";
import { NativeWebViews } from "../features/NativeWebViews";
import { getPlatformProviders } from "../providers/PlatformProviders";
import { moveToTrash } from "../providers/NativeTrash";
import {
  ClipboardDriver,
  ImagePickOptions,
  NativeTrayHost,
  NotificationReply,
  NotificationsDriver,
  NshWebContext,
  PickedDescriptor,
  ShareDriver,
  SpeechDriver,
  SpeechReply,
  SystemReply,
  SystemRequest,
  TrayCommand,
  TrayDriver,
  WebCommand,
  WebEventPayload,
  WebSchemeResponse,
  WebSettings,
  WebViewsDriver,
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

interface StatusBarCommand {
  enabled?: boolean;
  lightContent?: boolean;
  animated?: boolean;
  reset?: boolean;
}

interface WindowApplyPayload {
  windowId: number;
  capture?: boolean;
  topmost?: boolean;
  resizable?: boolean;
  minimizable?: boolean;
  maximizable?: boolean;
  closable?: boolean;
  touchable?: boolean;
  minWidth?: number;
  minHeight?: number;
  maxWidth?: number;
  maxHeight?: number;
  clearMinSize?: boolean;
  clearMaxSize?: boolean;
  decorVisible?: boolean;
  decorHeight?: number;
  buttonsVisible?: boolean;
}

interface WindowMovePayload {
  windowId: number;
  x: number;
  y: number;
}

interface PickMetaItem {
  name: string;
  mime?: string;
  width?: number;
  height?: number;
}

interface MobileChange {
  name: string;
  value: ESObject;
  removed: boolean;
}

interface Message {
  extra?: ExtraCommand;
  mobile?: string;
  changes?: MobileChange[];
  kind: string;
  target: number;
  window: number;
  generation?: number;
  rect?: Rect;
  video?: VideoProps;
  seconds?: number;
  settings?: WebSettings;
  recreate?: boolean;
  command?: WebCommand;
  schemeResponse?: WebSchemeResponse;
  request?: SystemRequest;
  tray?: TrayCommand;
  text?: string;
  interim?: boolean;
  limit?: number;
  maxDimension?: number;
  quality?: number;
  compatible?: boolean;
  filters?: string[];
  statusBar?: StatusBarCommand;
  orientations?: number;
  windowApply?: WindowApplyPayload;
  windowMove?: WindowMovePayload;
  interceptQuit?: boolean;
  quitApproved?: boolean;
  quitToken?: number;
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
  buffering?: boolean;
  message?: string;
  code?: number;
  url?: string;
  phase?: string;
  error?: string;
  attached?: boolean;
  generation?: number;
}

interface EnvUpdatePayload {
  locales: string[];
  region: string;
  is24HourClock: boolean;
  timeZone: string;
  fontSizeScale: number;
  screenReader: boolean;
  reduceMotion: boolean;
}

interface WindowRegions {
  display: number;
  offset: number[];
  cutouts: number[][];
  creases: number[][];
}

interface WindowMetricsPayload {
  regions?: WindowRegions;
  windowId: number;
  titleBarTop?: number;
  titleBarRight?: number;
  titleBarLeft?: number;
  minimized?: boolean;
  visible?: boolean;
}

interface WatchedWindowState {
  win: window.Window;
  defaultLimits?: window.WindowLimits;
  onTitleButtons: (rect: window.TitleButtonRect) => void;
  onWindowEvent: (ev: window.WindowEventType) => void;
  onWindowStatus: (status: window.WindowStatusType) => void;
  onGeometry: () => void;
}

interface PendingQuitResolver {
  token: number;
  resolve: (cancel: boolean) => void;
  timerId: number;
}

function isDesktopDevice(): boolean {
  try {
    const dt = (deviceInfo.deviceType ?? "").trim().toLowerCase();
    return dt === "2in1" || dt === "pc" || dt === "desktop";
  } catch {
    return false;
  }
}

function resolvePreferredOrientation(mask: number): window.Orientation {
  const PORTRAIT = 1;
  const PORTRAIT_UPSIDE_DOWN = 2;
  const LANDSCAPE_LEFT = 4;
  const LANDSCAPE_RIGHT = 8;
  switch (mask & 0x0f) {
    case PORTRAIT:
      return window.Orientation.PORTRAIT;
    case PORTRAIT_UPSIDE_DOWN:
      return window.Orientation.PORTRAIT_INVERTED;
    case LANDSCAPE_LEFT:
      return window.Orientation.LANDSCAPE;
    case LANDSCAPE_RIGHT:
      return window.Orientation.LANDSCAPE_INVERTED;
    case PORTRAIT | PORTRAIT_UPSIDE_DOWN:
      return window.Orientation.AUTO_ROTATION_PORTRAIT_RESTRICTED;
    case LANDSCAPE_LEFT | LANDSCAPE_RIGHT:
      return window.Orientation.AUTO_ROTATION_LANDSCAPE_RESTRICTED;
    default:
      return window.Orientation.AUTO_ROTATION_RESTRICTED;
  }
}

function safeAvoidAreaVisible(win: window.Window, areaType: window.AvoidAreaType): boolean {
  try {
    return win.getWindowAvoidArea(areaType).visible;
  } catch {
    return true;
  }
}

function readSystemEnv(config?: Configuration): EnvUpdatePayload {
  let locales: string[] = [];
  try {
    const prefs = i18n.System.getPreferredLanguageList();
    if (Array.isArray(prefs)) {
      for (let i = 0; i < prefs.length; i++) {
        if (typeof prefs[i] === "string" && prefs[i].length > 0) {
          locales.push(prefs[i]);
        }
      }
    }
  } catch {}
  let region = "";
  try {
    const sysLocale = i18n.System.getSystemLocaleInstance();
    const tag = sysLocale.toString();
    if (locales.length === 0 && tag.length > 0) {
      locales = [tag];
    }
    if (typeof sysLocale.region === "string" && sysLocale.region.length > 0) {
      region = sysLocale.region;
    }
  } catch {}
  if (region.length === 0) {
    try {
      region = i18n.System.getSystemRegion();
    } catch {}
  }
  let is24HourClock = true;
  try {
    is24HourClock = i18n.System.is24HourClock();
  } catch {}
  let timeZone = "";
  try {
    timeZone = i18n.getTimeZone().getID();
  } catch {}
  let fontSizeScale = 1.0;
  if (config && typeof config.fontSizeScale === "number" && config.fontSizeScale > 0) {
    fontSizeScale = config.fontSizeScale;
  }
  let screenReader = false;
  try {
    if (accessibility.isOpenTouchGuideSync()) {
      screenReader = true;
    }
  } catch {}
  if (!screenReader) {
    try {
      if (deviceInfo.sdkApiVersion >= 18 && accessibility.isScreenReaderOpenSync()) {
        screenReader = true;
      }
    } catch {}
  }
  let reduceMotion = false;
  try {
    if (deviceInfo.sdkApiVersion >= 23 && accessibility.isAnimationReduceEnabledSync()) {
      reduceMotion = true;
    }
  } catch {}
  return {
    locales,
    region,
    is24HourClock,
    timeZone,
    fontSizeScale,
    screenReader,
    reduceMotion,
  };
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
  builder?: BuilderNode<[VideoParams]>;
  player?: AvVideoPlayer;
  mobile?: NativeTabBar | NativeMenuButton | NativeContextMenu;
  private rect?: Rect;

  updateMobile(session: number, id: number, name: string, changes: MobileChange[]): void {
    if (!this.mobile) {
      const emit = (event: string, value: ESObject): void => {
        native.gpuiEvent(session, id, "mobile-event", JSON.stringify({ name: event, data: value }));
      };
      const size = (width: number, height: number): void => {
        native.gpuiEvent(session, id, "mobile-size", JSON.stringify({ width: width, height: height }));
      };
      const context: TabBarContext = {
        name: name, size: size, emit: emit,
        valueChanged: (value: ESObject): void => emit("valueChanged", value),
        change: (index: number): void => emit("change", index),
        height: (height: number): void => size(0, height),
        rasterizeSvg: (svg: string, max: number): TabSvgIcon | null => native.gpuiTabIcon(svg, max) ?? null,
      };
      if (name === "nsh/menu-button") {
        this.mobile = new NativeMenuButton(this.ui, context);
      } else if (name === "nsh/context-menu") {
        this.mobile = new NativeContextMenu(this.ui, context);
      } else {
        this.mobile = new NativeTabBar(this.ui, context);
      }
      this.attach(this.mobile.node);
      this.layout(this.rect);
    }
    this.mobile.updateProps(changes);
  }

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

  relayout(): void {
    this.layout(this.rect);
  }

  layout(rect?: Rect): void {
    this.rect = rect;
    if (this.player?.fullscreen) {
      this.clip.commonAttribute.position({ x: 0, y: 0 }).width("100%").height("100%")
        .zIndex(10000).visibility(Visibility.Visible);
      this.box.commonAttribute.position({ x: 0, y: 0 }).width("100%").height("100%");
      return;
    }
    this.clip.commonAttribute.zIndex(0);
    if (rect && this.mobile && !(this.mobile instanceof NativeTabBar)) {
      this.mobile.setSize(rect.width, rect.height);
    }
    if (!rect) {
      this.clip.commonAttribute.visibility(Visibility.Hidden);
      return;
    }
    this.clip.commonAttribute
      .position({ x: rect.left, y: rect.top })
      .width(rect.w)
      .height(rect.h)
      .visibility(Visibility.Visible);
    this.box.commonAttribute
      .position({ x: rect.x - rect.left, y: rect.y - rect.top })
      .width(rect.width)
      .height(rect.height);
  }

  attach(node: FrameNode | null): void {
    if (this.content) {
      this.box.removeChild(this.content);
    }
    this.content = node;
    if (node) {
      this.box.appendChild(node);
    }
  }

  video(
    id: number,
    props: VideoProps,
    abilityContext: common.UIAbilityContext,
    emit: (phase: string, data: Reply) => void,
  ): void {
    if (this.player) {
      this.player.update(props);
      return;
    }
    if (!props.src) {
      return;
    }
    this.player = new AvVideoPlayer(
      id,
      props,
      abilityContext,
      (phase: string, data: VideoReply): void => {
        emit(phase, {
          time: data.time,
          duration: data.duration,
          width: data.width,
          height: data.height,
          buffering: data.buffering,
          message: data.message,
          code: data.code,
          url: data.url,
        });
      },
    );
    this.builder = new BuilderNode<[VideoParams]>(this.ui);
    this.builder.build(
      wrapBuilder(buildNativeVideo),
      { player: this.player },
      { nestingBuilderSupported: true },
    );
    this.attach(this.builder.getFrameNode());
  }

  clearVideo(): void {
    if (!this.player) {
      return;
    }
    if (this.player.fullscreen) {
      this.player.onFullscreen?.(false);
    }
    this.player.dispose();
    this.attach(null);
    this.builder?.dispose();
    this.player = undefined;
    this.builder = undefined;
  }

  close(): void {
    if (this.mobile) {
      this.attach(null);
      this.mobile.dispose();
      this.mobile = undefined;
    }
    this.clearVideo();
    this.attach(null);
    this.root.removeChild(this.clip);
    this.clip.removeChild(this.box);
    this.box.dispose();
    this.clip.dispose();
  }
}

const activeHosts: NativeHost[] = [];
const pendingSharedUrls: string[] = [];
let sharedStageSeq: number = 0;
let sharedStageWork: Promise<void> = Promise.resolve();
const MAX_SHARED_FILES = 16;
const MAX_SHARED_FILE_BYTES = 64 * 1024 * 1024;
const MAX_SHARED_BATCH_BYTES = 128 * 1024 * 1024;
const SHARED_COPY_CHUNK = 64 * 1024;

interface PinnedSharedFile {
  fd: number;
  name: string;
}

interface StagedSharedFile {
  url?: string;
  bytes: number;
}

function sanitizeSharedName(rawUri: string, index: number): string {
  let path = rawUri;
  if (rawUri.startsWith("file://")) {
    try {
      path = new fileUri.FileUri(rawUri).path;
    } catch {
      path = rawUri.slice(7);
    }
  }
  const clean = path.split("?")[0].split("#")[0];
  const slash = clean.lastIndexOf("/");
  let name = slash >= 0 ? clean.slice(slash + 1) : clean;
  try {
    name = decodeURIComponent(name);
  } catch {}
  name = name.replace(/[\\/\0]/g, "_").trim();
  if (name.length === 0 || name === "." || name === "..") {
    return `shared_${index}`;
  }
  return name;
}

function pathToFileUrl(path: string): string {
  const parts = path.split("/");
  const encoded: string[] = [];
  for (let i = 0; i < parts.length; i++) {
    if (parts[i].length === 0) {
      continue;
    }
    encoded.push(encodeURIComponent(parts[i]));
  }
  return `file:///${encoded.join("/")}`;
}

function deliverSharedUrl(url: string): void {
  if (url.length === 0) {
    return;
  }
  for (let i = activeHosts.length - 1; i >= 0; i--) {
    if (activeHosts[i].emitOpenUrl(url)) {
      return;
    }
  }
  if (pendingSharedUrls.length >= 64) {
    pendingSharedUrls.shift();
  }
  pendingSharedUrls.push(url);
}

async function stageSharedFile(
  rootDir: string,
  pinned: PinnedSharedFile,
  maxBytes: number,
): Promise<StagedSharedFile> {
  const subDir = `${rootDir}/${Date.now()}-${++sharedStageSeq}`;
  const destPath = `${subDir}/${pinned.name}`;
  let destFile: fs.File | undefined = undefined;
  let written = 0;
  let ok = false;
  try {
    fs.mkdirSync(subDir, true);
    destFile = fs.openSync(
      destPath,
      fs.OpenMode.CREATE | fs.OpenMode.WRITE_ONLY | fs.OpenMode.TRUNC,
    );
    const buffer = new ArrayBuffer(SHARED_COPY_CHUNK);
    while (true) {
      const read = await fs.read(pinned.fd, buffer);
      if (read <= 0) {
        break;
      }
      if (written + read > maxBytes) {
        return { bytes: 0 };
      }
      let offset = 0;
      while (offset < read) {
        const remaining = read - offset;
        const chunk: ArrayBuffer = offset === 0 ? buffer : buffer.slice(offset, read);
        const wrote = await fs.write(destFile.fd, chunk, { length: remaining });
        if (wrote <= 0 || wrote > remaining) {
          return { bytes: 0 };
        }
        offset += wrote;
      }
      written += read;
    }
    ok = true;
    return { url: pathToFileUrl(destPath), bytes: written };
  } catch {
    return { bytes: 0 };
  } finally {
    if (destFile !== undefined) {
      try {
        fs.closeSync(destFile.fd);
      } catch {}
    }
    try {
      fs.closeSync(pinned.fd);
    } catch {}
    if (!ok) {
      try {
        fs.unlinkSync(destPath);
      } catch {}
      try {
        fs.rmdirSync(subDir);
      } catch {}
    }
  }
}

/**
 * Collects shared files from `want.parameters["ability.params.stream"]` (and
 * `want.uri` for share actions), pins temporary URI read grants synchronously
 * before `onCreate`/`onNewWant` returns, stages them under `${cacheDir}/nsh-shared`,
 * and forwards `file:///...` URLs into `open_url`.
 */
export function onSharedFilesWant(want: Want, context: common.UIAbilityContext): boolean {
  const uris: string[] = [];
  const seen: Set<string> = new Set();
  const stream = want.parameters?.["ability.params.stream"];
  if (Array.isArray(stream)) {
    const list = stream as Object[];
    for (let i = 0; i < list.length && uris.length < MAX_SHARED_FILES; i++) {
      const item: Object = list[i];
      if (typeof item === "string" && item.length > 0 && !seen.has(item)) {
        seen.add(item);
        uris.push(item);
      }
    }
  }
  const isShareAction =
    want.action === "ohos.want.action.sendData" ||
    want.action === "ohos.want.action.sendMultipleData";
  if (
    isShareAction &&
    typeof want.uri === "string" &&
    want.uri.length > 0 &&
    !seen.has(want.uri) &&
    uris.length < MAX_SHARED_FILES
  ) {
    seen.add(want.uri);
    uris.push(want.uri);
  }
  if (uris.length === 0) {
    return false;
  }

  const cacheDir = context.cacheDir;
  const filesDir = context.filesDir;
  const directUrls: string[] = [];
  const pinned: PinnedSharedFile[] = [];
  for (let i = 0; i < uris.length; i++) {
    const uri = uris[i];
    const lower = uri.toLowerCase();
    if (!lower.startsWith("file:") && !lower.startsWith("content:") && !lower.startsWith("datashare:")) {
      directUrls.push(uri);
      continue;
    }
    if (lower.startsWith("file:")) {
      let localPath = "";
      try {
        localPath = new fileUri.FileUri(uri).path;
      } catch {}
      if (
        localPath.length > 0 &&
        (localPath.startsWith(`${cacheDir}/`) || localPath.startsWith(`${filesDir}/`))
      ) {
        directUrls.push(pathToFileUrl(localPath));
        continue;
      }
    }
    try {
      const file = fs.openSync(uri, fs.OpenMode.READ_ONLY);
      pinned.push({ fd: file.fd, name: sanitizeSharedName(uri, i) });
    } catch {}
  }

  if (directUrls.length === 0 && pinned.length === 0) {
    return false;
  }
  const sharedRoot = `${cacheDir}/nsh-shared`;
  sharedStageWork = sharedStageWork
    .then(async (): Promise<void> => {
      for (let i = 0; i < directUrls.length; i++) {
        deliverSharedUrl(directUrls[i]);
      }
      let remainingBatch = MAX_SHARED_BATCH_BYTES;
      for (let i = 0; i < pinned.length; i++) {
        const limit = Math.min(MAX_SHARED_FILE_BYTES, remainingBatch);
        if (limit <= 0) {
          try {
            fs.closeSync(pinned[i].fd);
          } catch {}
          continue;
        }
        const staged = await stageSharedFile(sharedRoot, pinned[i], limit);
        if (staged.url) {
          remainingBatch -= staged.bytes;
          deliverSharedUrl(staged.url);
        }
      }
    })
    .catch((): void => {});
  return true;
}

export function onNativePrepareToTerminateAsync(): Promise<boolean> | null {
  for (let i = activeHosts.length - 1; i >= 0; i--) {
    const host = activeHosts[i];
    if (host.isSystemQuitIntercepted()) {
      return host.requestSystemQuit();
    }
  }
  return null;
}

export class NativeHost extends AsyncPluginBase implements NshWebContext {
  readonly id: string = "nsh.native";
  readonly requires: BridgeContextRequirement[] = [];
  private session: number = 0;
  private windows: WindowManager = WindowManager.getInstance();
  private slots: Map<number, Slot> = new Map();
  private web?: WebViewsDriver;
  private extras?: ExtraServices;
  private speech?: SpeechDriver;
  private share?: ShareDriver;
  private tray?: TrayDriver;
  private clipboard?: ClipboardDriver;
  private notifications?: NotificationsDriver;
  private trayTarget: number = 0;
  private ready: boolean = false;
  private queued: Message[] = [];
  private readonly desktop: boolean = isDesktopDevice();
  private mainParked: boolean = false;
  private interceptQuit: boolean = false;
  private nextQuitToken: number = 1;
  private pendingQuit?: PendingQuitResolver;
  private watchedWindows: Map<number, WatchedWindowState> = new Map();
  private savedBars?: window.SystemBarProperties;
  private savedStatusVisible: boolean = true;
  private savedNavigationVisible: boolean = true;
  private barsWork: Promise<void> = Promise.resolve();
  private savedOrientation?: window.Orientation;
  private orientationWork: Promise<void> = Promise.resolve();
  private lastConfig?: Configuration;

  private onDevUrl = (url: string): void => {
    if (this.session !== 0 && url.length > 0) {
      native.gpuiEvent(this.session, 0, "dev-url", JSON.stringify({ url }));
    }
  };

  private onConfigUpdate = (config?: Configuration): void => {
    this.lastConfig = config;
    this.pushEnvUpdate(config);
  };

  private onReopenAbility = (): void => {
    this.restoreMainWindow();
    if (this.session !== 0) {
      native.gpuiEvent(this.session, 0, "reopen", "{}");
    }
  };

  private onAccessibilityChange = (_enabled: boolean): void => {
    this.pushEnvUpdate(this.lastConfig);
  };

  private onReduceMotionChange = (_enabled: boolean): void => {
    this.pushEnvUpdate(this.lastConfig);
  };

  onInstall(context: BridgePluginHookContext): void {
    activeHosts.push(this);
    this.web = new NativeWebViews();
    this.share = new NativeShare();
    this.notifications = new NativeNotifications(context.abilityContext);
    const trayHost: NativeTrayHost = {
      isClosed: (): boolean => this.session === 0,
      isMainParked: (): boolean => this.mainParked,
      showMainWindow: (): void => {
        this.restoreMainWindow();
      },
      onRightMenuWillSelect: (): void => {},
      runForTrayRemoval: async (remove: (retry: boolean) => Promise<void>): Promise<void> =>
        remove(false),
      emit: (kind: string, payload: string): void => {
        if (this.session === 0) {
          return;
        }
        if (kind === "reopen") {
          this.restoreMainWindow();
          native.gpuiEvent(this.session, this.trayTarget, "reopen", payload);
        } else {
          native.gpuiEvent(this.session, this.trayTarget, "tray", payload);
        }
      },
    };
    this.tray = new NativeTray(context.abilityContext, trayHost);
    this.speech = new NativeSpeech(context.abilityContext);
    this.extras = new ExtraServices(context.abilityContext);
    this.session = native.gpuiConnect(
      (raw: string): void => {
        if (this.session === 0) {
          return;
        }
        const msg = JSON.parse(raw) as Message;
        if (this.ready) {
          this.dispatch(msg);
        } else {
          this.queued.push(msg);
        }
      },
      this.speech !== undefined && getPlatformProviders().speech.isAvailable(),
      this.web !== undefined,
      this.extras.capabilities(),
    );
    this.extras.connect(this.session);
    const devUrl = AppStorage.get<string>("nsh.devUrl");
    if (typeof devUrl === "string" && devUrl.length > 0) {
      this.onDevUrl(devUrl);
    }
    if (pendingSharedUrls.length > 0 && this.session !== 0) {
      const queuedUrls = pendingSharedUrls.splice(0);
      for (let i = 0; i < queuedUrls.length; i++) {
        this.emitOpenUrl(queuedUrls[i]);
      }
    }
    this.lastConfig = context.abilityContext.config;
    context.abilityContext.eventHub.on("nsh.devUrl", this.onDevUrl);
    context.abilityContext.eventHub.on("nsh.configUpdate", this.onConfigUpdate);
    context.abilityContext.eventHub.on("nsh.reopen", this.onReopenAbility);
    try {
      accessibility.on("touchGuideStateChange", this.onAccessibilityChange);
    } catch {}
    try {
      if (deviceInfo.sdkApiVersion >= 18) {
        accessibility.on("screenReaderStateChange", this.onAccessibilityChange);
      }
    } catch {}
    try {
      if (deviceInfo.sdkApiVersion >= 23) {
        accessibility.onAnimationReduceStateChange(this.onReduceMotionChange);
      }
    } catch {}
  }

  onLifecycle(event: BridgeLifecycleEvent, _context: BridgePluginHookContext): void {
    if (event.kind === "ui-context-ready") {
      this.ready = true;
      if (!this.clipboard) {
        this.clipboard = new NativeClipboard(this.getUIContext());
      }
      native.gpuiWindows(this.session, this.windows.getAllWindowIds());
      this.watchWindow(0);
      this.pushEnvUpdate(this.lastConfig);
      this.queued.splice(0).forEach((msg: Message): void => this.dispatch(msg));
    } else if (event.kind === "ui-context-destroy") {
      this.ready = false;
      this.unwatchAllWindows();
      this.clipboard?.close();
      this.clipboard = undefined;
      if (this.session !== 0) {
        native.gpuiEvent(this.session, 0, "slots-reset", "{}");
      }
      this.clear();
    }
  }

  async invokeAsync(
    _action: string,
    _request: BridgeTypedValue,
    _context: BridgeCallContext,
  ): Promise<BridgeTypedValue> {
    throw new Error("NSH sends native commands through gpuiConnect");
  }

  onDispose(context: BridgePluginHookContext): void {
    const idx = activeHosts.indexOf(this);
    if (idx >= 0) {
      activeHosts.splice(idx, 1);
    }
    this.resolvePendingQuit(false);
    context.abilityContext.eventHub.off("nsh.devUrl", this.onDevUrl);
    context.abilityContext.eventHub.off("nsh.configUpdate", this.onConfigUpdate);
    context.abilityContext.eventHub.off("nsh.reopen", this.onReopenAbility);
    try {
      accessibility.off("touchGuideStateChange", this.onAccessibilityChange);
    } catch {}
    try {
      if (deviceInfo.sdkApiVersion >= 18) {
        accessibility.off("screenReaderStateChange", this.onAccessibilityChange);
      }
    } catch {}
    try {
      if (deviceInfo.sdkApiVersion >= 23) {
        accessibility.offAnimationReduceStateChange(this.onReduceMotionChange);
      }
    } catch {}
    this.unwatchAllWindows();
    native.gpuiDisconnect(this.session);
    this.extras?.close();
    this.session = 0;
    this.speech?.close();
    this.share?.close();
    this.clipboard?.close();
    this.clipboard = undefined;
    this.notifications?.close();
    this.notifications = undefined;
    this.tray?.removeSync();
    this.clear();
    this.queued = [];
  }

  emitOpenUrl(url: string): boolean {
    if (this.session === 0 || url.length === 0) {
      return false;
    }
    native.gpuiEvent(this.session, 0, "open-url", JSON.stringify({ url }));
    return true;
  }

  isSystemQuitIntercepted(): boolean {
    return this.session !== 0 && this.interceptQuit;
  }

  requestSystemQuit(): Promise<boolean> {
    if (this.session === 0) {
      return Promise.resolve(false);
    }
    this.resolvePendingQuit(true);
    const token = this.nextQuitToken++;
    return new Promise<boolean>((resolve: (cancel: boolean) => void): void => {
      const timerId = setTimeout((): void => {
        if (this.pendingQuit && this.pendingQuit.token === token) {
          this.pendingQuit = undefined;
          if (this.session !== 0) {
            native.gpuiEvent(this.session, 0, "quit-timeout", JSON.stringify({ token }));
          }
          resolve(true);
        }
      }, 8000);
      this.pendingQuit = { token, resolve, timerId };
      native.gpuiEvent(this.session, 0, "quit-system", JSON.stringify({ token }));
    });
  }

  private resolvePendingQuit(cancel: boolean, token?: number): void {
    const pending = this.pendingQuit;
    if (!pending) {
      return;
    }
    if (token !== undefined && token !== 0 && pending.token !== token) {
      return;
    }
    this.pendingQuit = undefined;
    clearTimeout(pending.timerId);
    pending.resolve(cancel);
  }

  private pushEnvUpdate(config?: Configuration): void {
    if (this.session === 0) {
      return;
    }
    const payload = readSystemEnv(config ?? this.getContext().abilityContext.config);
    native.gpuiEvent(this.session, 0, "env-update", JSON.stringify(payload));
  }

  private resolveWindow(windowId: number): window.Window | undefined {
    try {
      if (windowId === 0) {
        return this.getContext().getWindow();
      }
      return this.windows.getWindow(windowId);
    } catch {
      return undefined;
    }
  }

  private emitWindowMetrics(windowId: number, patch: WindowMetricsPayload): void {
    if (this.session === 0) {
      return;
    }
    patch.windowId = windowId;
    native.gpuiEvent(this.session, 0, "window-metrics", JSON.stringify(patch));
  }

  private reportTitleBarMetrics(windowId: number, win: window.Window, rect?: window.TitleButtonRect): void {
    if (!this.desktop) {
      return;
    }
    let decorHeight = 0;
    try {
      decorHeight = win.getWindowDecorHeight();
    } catch {}
    let btnRect = rect;
    if (!btnRect) {
      try {
        btnRect = win.getTitleButtonRect();
      } catch {}
    }
    let titleBarTop = decorHeight > 0 ? decorHeight : 0;
    let titleBarRight = 0;
    if (btnRect) {
      titleBarRight = Math.max(0, btnRect.right + btnRect.width);
      titleBarTop = Math.max(titleBarTop, btnRect.top + btnRect.height);
    }
    if (titleBarTop > 0 || titleBarRight > 0) {
      this.emitWindowMetrics(windowId, {
        windowId,
        titleBarTop,
        titleBarRight,
        titleBarLeft: 0,
      });
    }
  }

  private reportRegions(windowId: number, win: window.Window): void {
    try {
      const props = win.getWindowProperties();
      const rect = props.windowRect;
      const ui = win.getUIContext();
      const regions: WindowRegions = {
        display: props.displayId ?? display.getDefaultDisplaySync().id,
        offset: [ui.px2vp(rect.left), ui.px2vp(rect.top)],
        cutouts: [],
        creases: [],
      };
      const area = win.getWindowAvoidArea(window.AvoidAreaType.TYPE_CUTOUT);
      for (const r of [area.topRect, area.bottomRect, area.leftRect, area.rightRect]) {
        if (r.width > 0 && r.height > 0) {
          regions.cutouts.push([ui.px2vp(r.left), ui.px2vp(r.top), ui.px2vp(r.width), ui.px2vp(r.height)]);
        }
      }
      try {
        const fold = display.getCurrentFoldCreaseRegion();
        if (fold && fold.displayId === props.displayId) {
          for (const r of fold.creaseRects) {
            regions.creases.push([ui.px2vp(r.left - rect.left), ui.px2vp(r.top - rect.top),
              ui.px2vp(r.width), ui.px2vp(r.height)]);
          }
        }
      } catch {}
      this.emitWindowMetrics(windowId, { windowId: windowId, regions: regions });
    } catch {}
  }

  private watchWindow(windowId: number): void {
    if (this.watchedWindows.has(windowId)) {
      const existing = this.watchedWindows.get(windowId);
      if (existing) {
        this.reportTitleBarMetrics(windowId, existing.win);
      }
      return;
    }
    const win = this.resolveWindow(windowId);
    if (!win) {
      return;
    }
    const onTitleButtons = (rect: window.TitleButtonRect): void => {
      this.reportTitleBarMetrics(windowId, win, rect);
    };
    const onWindowEvent = (ev: window.WindowEventType): void => {
      if (ev === window.WindowEventType.WINDOW_SHOWN || ev === window.WindowEventType.WINDOW_ACTIVE) {
        if (windowId === 0) {
          this.mainParked = false;
        }
        this.emitWindowMetrics(windowId, { windowId, visible: true, minimized: false });
      } else if (ev === window.WindowEventType.WINDOW_HIDDEN) {
        this.emitWindowMetrics(windowId, { windowId, visible: false });
      }
    };
    const onWindowStatus = (status: window.WindowStatusType): void => {
      if (status === window.WindowStatusType.MINIMIZE) {
        this.emitWindowMetrics(windowId, { windowId, minimized: true, visible: false });
      } else if (
        status === window.WindowStatusType.FLOATING ||
        status === window.WindowStatusType.MAXIMIZE ||
        status === window.WindowStatusType.FULL_SCREEN ||
        status === window.WindowStatusType.SPLIT_SCREEN
      ) {
        if (windowId === 0) {
          this.mainParked = false;
        }
        this.emitWindowMetrics(windowId, { windowId, minimized: false, visible: true });
      }
    };
    try {
      if (this.desktop) {
        win.on("windowTitleButtonRectChange", onTitleButtons);
      }
    } catch {}
    try {
      win.on("windowEvent", onWindowEvent);
    } catch {}
    try {
      win.on("windowStatusChange", onWindowStatus);
    } catch {}
    let defaultLimits: window.WindowLimits | undefined;
    try {
      defaultLimits = win.getWindowLimits();
    } catch {}
    const onGeometry = (): void => this.reportRegions(windowId, win);
    try { win.on("avoidAreaChange", onGeometry); } catch {}
    try { win.on("windowRectChange", onGeometry); } catch {}
    try { display.on("foldStatusChange", onGeometry); } catch {}
    onGeometry();
    this.watchedWindows.set(windowId, {
      onGeometry,
      win,
      defaultLimits,
      onTitleButtons,
      onWindowEvent,
      onWindowStatus,
    });
    this.reportTitleBarMetrics(windowId, win);
  }

  private unwatchWindow(windowId: number): void {
    const entry = this.watchedWindows.get(windowId);
    if (!entry) {
      return;
    }
    this.watchedWindows.delete(windowId);
    try { entry.win.off("avoidAreaChange", entry.onGeometry); } catch {}
    try { entry.win.off("windowRectChange", entry.onGeometry); } catch {}
    try { display.off("foldStatusChange", entry.onGeometry); } catch {}
    try {
      entry.win.off("windowTitleButtonRectChange", entry.onTitleButtons);
    } catch {}
    try {
      entry.win.off("windowEvent", entry.onWindowEvent);
    } catch {}
    try {
      entry.win.off("windowStatusChange", entry.onWindowStatus);
    } catch {}
  }

  private unwatchAllWindows(): void {
    for (const id of Array.from(this.watchedWindows.keys())) {
      this.unwatchWindow(id);
    }
  }

  private restoreMainWindow(): void {
    this.mainParked = false;
    try {
      const mainWin = this.getContext().getWindow();
      mainWin
        .restore()
        .catch((): Promise<void> => mainWin.showWindow())
        .catch((): void => {});
    } catch {
      try {
        this.windows.restoreWindow(0);
      } catch {}
    }
  }

  private applyWindowSettings(payload: WindowApplyPayload): void {
    const win = this.resolveWindow(payload.windowId);
    if (!win) {
      return;
    }
    this.watchWindow(payload.windowId);
    if (payload.capture !== undefined) {
      try {
        win.setWindowPrivacyMode(!payload.capture).catch((): void => {});
      } catch {}
    }
    if (payload.topmost !== undefined) {
      try {
        win.setWindowTopmost(payload.topmost).catch((): void => {});
      } catch {}
    }
    if (payload.resizable !== undefined) {
      try {
        win.setResizeByDragEnabled(payload.resizable).catch((): void => {});
      } catch {}
    }
    if (payload.touchable !== undefined) {
      try {
        win.setWindowTouchable(payload.touchable).catch((): void => {});
      } catch {}
    }
    if (
      payload.minWidth !== undefined ||
      payload.minHeight !== undefined ||
      payload.maxWidth !== undefined ||
      payload.maxHeight !== undefined ||
      payload.clearMinSize === true ||
      payload.clearMaxSize === true
    ) {
      const saved = this.watchedWindows.get(payload.windowId)?.defaultLimits;
      const limits: window.WindowLimits = {};
      if (payload.clearMinSize) {
        limits.minWidth =
          saved?.minWidth !== undefined && saved.minWidth > 0 ? saved.minWidth : 1;
        limits.minHeight =
          saved?.minHeight !== undefined && saved.minHeight > 0 ? saved.minHeight : 1;
      } else {
        if (payload.minWidth !== undefined) {
          limits.minWidth = Math.max(1, Math.round(payload.minWidth));
        }
        if (payload.minHeight !== undefined) {
          limits.minHeight = Math.max(1, Math.round(payload.minHeight));
        }
      }
      if (payload.clearMaxSize) {
        limits.maxWidth =
          saved?.maxWidth !== undefined && saved.maxWidth > 0 ? saved.maxWidth : 16384;
        limits.maxHeight =
          saved?.maxHeight !== undefined && saved.maxHeight > 0 ? saved.maxHeight : 16384;
      } else {
        if (payload.maxWidth !== undefined) {
          limits.maxWidth = Math.max(1, Math.round(payload.maxWidth));
        }
        if (payload.maxHeight !== undefined) {
          limits.maxHeight = Math.max(1, Math.round(payload.maxHeight));
        }
      }
      try {
        win.setWindowLimits(limits).catch((): void => {});
      } catch {}
    }
    if (payload.decorVisible !== undefined) {
      try {
        win.setWindowDecorVisible(payload.decorVisible);
      } catch {}
    }
    if (payload.decorHeight !== undefined && payload.decorHeight > 0) {
      const clamped = Math.max(37, Math.min(112, Math.round(payload.decorHeight)));
      try {
        win.setWindowDecorHeight(clamped);
      } catch {}
    }
    if (
      payload.buttonsVisible !== undefined ||
      payload.maximizable !== undefined ||
      payload.minimizable !== undefined ||
      payload.closable !== undefined
    ) {
      const allVisible = payload.buttonsVisible ?? true;
      const showMax = allVisible && (payload.maximizable ?? true);
      const showMin = allVisible && (payload.minimizable ?? true);
      const showClose = allVisible && (payload.closable ?? true);
      try {
        win.setWindowTitleButtonVisible(showMax, showMin, showClose);
      } catch {}
    }
    this.reportTitleBarMetrics(payload.windowId, win);
  }

  private updateStatusBar(cmd: StatusBarCommand): void {
    if (this.desktop) {
      return;
    }
    const win = this.resolveWindow(0);
    if (!win) {
      return;
    }
    this.barsWork = this.barsWork
      .then(async (): Promise<void> => {
        if (cmd.reset) {
          const saved = this.savedBars;
          if (!saved) {
            return;
          }
          this.savedBars = undefined;
          await win.setWindowSystemBarProperties(saved);
          await win.setSpecificSystemBarEnabled("status", this.savedStatusVisible);
          await win.setSpecificSystemBarEnabled("navigationIndicator", this.savedNavigationVisible);
          return;
        }
        if (!this.savedBars) {
          try {
            this.savedBars = win.getWindowSystemBarProperties();
          } catch {
            this.savedBars = {};
          }
          this.savedStatusVisible = safeAvoidAreaVisible(win, window.AvoidAreaType.TYPE_SYSTEM);
          this.savedNavigationVisible = safeAvoidAreaVisible(
            win,
            window.AvoidAreaType.TYPE_NAVIGATION_INDICATOR,
          );
        }
        if (cmd.enabled !== undefined) {
          await win.setSpecificSystemBarEnabled("status", cmd.enabled, cmd.animated ?? false);
        }
        if (cmd.lightContent !== undefined) {
          await win.setWindowSystemBarProperties({
            statusBarContentColor: cmd.lightContent ? "#FFFFFFFF" : "#FF000000",
          });
        }
      })
      .catch((error: Object): void => {
        console.warn(`[NSH] statusBar update failed: ${String(error)}`);
      });
  }

  private updateOrientations(bits: number): void {
    if (this.desktop) {
      return;
    }
    const win = this.resolveWindow(0);
    if (!win) {
      return;
    }
    const mask = bits & 0x0f;
    this.orientationWork = this.orientationWork
      .then(async (): Promise<void> => {
        if (mask === 0) {
          const saved = this.savedOrientation;
          if (saved === undefined) {
            return;
          }
          this.savedOrientation = undefined;
          await win.setPreferredOrientation(saved);
          return;
        }
        if (this.savedOrientation === undefined) {
          try {
            this.savedOrientation = win.getPreferredOrientation();
          } catch {
            this.savedOrientation = window.Orientation.UNSPECIFIED;
          }
        }
        await win.setPreferredOrientation(resolvePreferredOrientation(mask));
      })
      .catch((error: Object): void => {
        console.warn(`[NSH] orientation update failed: ${String(error)}`);
      });
  }

  private deliverPicked(targetId: number, files: PickedDescriptor[]): void {
    if (this.session === 0) {
      return;
    }
    const fds: number[] = [];
    const meta: PickMetaItem[] = [];
    for (let i = 0; i < files.length; i++) {
      const f = files[i];
      fds.push(f.fd);
      meta.push({
        name: f.name,
        mime: f.mime,
        width: f.width,
        height: f.height,
      });
    }
    native.gpuiPicked(this.session, targetId, fds, JSON.stringify(meta));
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
    if (!slot) {
      return false;
    }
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

  webDownloadAllowed(id: number, url: string): boolean {
    return native.gpuiAllow(this.session, id, "download", url);
  }

  webMediaAllowed(id: number, kind: string): boolean {
    return native.gpuiAllow(this.session, id, kind, "");
  }

  webEvent(event: WebEventPayload): boolean {
    if (!this.isActive()) {
      return false;
    }
    native.gpuiEvent(this.session, event.targetId, event.phase, JSON.stringify(event));
    return true;
  }

  private emit(id: number, phase: string, reply: Reply): void {
    if (this.session === 0) {
      return;
    }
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
        const rawPath = request.uri ?? "";
        const uri = rawPath.includes("://") ? rawPath : fileUri.getUriFromPath(rawPath);
        const trashedUri = await moveToTrash(context, uri);
        let trashedPath = trashedUri ?? "";
        if (trashedPath.startsWith("file://")) {
          try {
            trashedPath = new fileUri.FileUri(trashedPath).path;
          } catch {}
        }
        reply = {
          uri: trashedPath,
          files: trashedPath.length > 0 ? JSON.stringify([trashedPath]) : undefined,
        };
      } else if (request.op === "open-url") {
        const url = request.uri ?? "";
        if (!url || !/^[A-Za-z][A-Za-z0-9+.-]*:\S+$/.test(url)) {
          reply = { opened: false };
        } else {
          let opened = false;
          try {
            await context.openLink(url, { appLinkingOnly: false });
            opened = true;
          } catch {
            try {
              await context.startAbility({
                action: "ohos.want.action.viewData",
                uri: url,
              });
              opened = true;
            } catch {
              opened = false;
            }
          }
          reply = { opened };
        }
      } else if (request.op === "open-app-settings") {
        try {
          await context.startAbility({
            bundleName: "com.huawei.hmos.settings",
            abilityName: "com.huawei.hmos.settings.MainAbility",
            uri: "application_info_entry",
            parameters: {
              pushParams: context.abilityInfo.bundleName,
            },
          });
          reply = { opened: true };
        } catch {
          reply = { opened: false };
        }
      } else if (request.op === "file-open-path") {
        const rawPath = request.uri ?? "";
        const uri = rawPath.includes("://") ? rawPath : fileUri.getUriFromPath(rawPath);
        await context.startAbility({
          action: "ohos.want.action.viewData",
          uri,
          flags: wantConstant.Flags.FLAG_AUTH_READ_URI_PERMISSION,
        });
        reply = { opened: true };
      } else if (request.op === "file-reveal-path") {
        const rawPath = request.uri ?? "";
        const uri = rawPath.includes("://") ? rawPath : fileUri.getUriFromPath(rawPath);
        await context.startAbility({
          action: "ohos.want.action.viewData",
          uri: "filemanager://openDirectory",
          parameters: {
            fileUri: uri,
          },
        });
        reply = { opened: true };
      } else if (request.op === "file-open-dialog") {
        const paths = await openFileDialog(
          context,
          request.count,
          request.name,
          request.paths,
          request.uri,
        );
        reply = { files: JSON.stringify(paths) };
      } else if (request.op === "file-save-dialog") {
        const paths = await saveFileDialog(
          context,
          request.name,
          request.paths,
          request.uri,
          request.contents,
        );
        reply = { files: JSON.stringify(paths) };
      } else if (request.op === "clipboard-write-html") {
        const clip = this.clipboard;
        if (clip) {
          const ok = await clip.writeTextHtml(request.text ?? "", request.html);
          reply = { has: ok };
        } else {
          reply = { has: false };
        }
      } else if (request.op.startsWith("clipboard-")) {
        const clip = this.clipboard;
        if (clip) {
          reply = await clip.execute(
            id,
            request.op,
            (): boolean => this.session === session,
            request.maxBytes,
          );
        } else {
          reply = { has: false, denied: true };
        }
      } else if (request.op === "notification-permission") {
        reply = this.notifications
          ? await this.notifications.permission(request.ask ?? false)
          : { permission: "unavailable" };
      } else if (request.op === "notification-show") {
        reply = this.notifications
          ? await this.notifications.show(
              request.name ?? "",
              request.title ?? "",
              request.body ?? "",
              request.silent ?? false,
            )
          : { shown: false };
      } else if (request.op === "notification-close") {
        if (this.notifications) {
          await this.notifications.cancel(request.name ?? "");
        }
        reply = {};
      } else if (request.op === "notification-close-all") {
        if (this.notifications) {
          await this.notifications.cancelAll();
        }
        reply = {};
      } else if (request.op === "notification-badge") {
        if (this.notifications) {
          await this.notifications.badge(request.count ?? 0);
        }
        reply = {};
      } else if (request.op === "notification-listen") {
        if (this.notifications) {
          const listenSession = this.session;
          this.notifications.listen((ev: NotificationReply): void => {
            if (this.session === listenSession && ev.pressed) {
              native.gpuiEvent(
                listenSession,
                id,
                "notification",
                JSON.stringify({ pressed: ev.pressed }),
              );
            }
          });
        }
        reply = {};
      } else {
        reply = { error: "Service unavailable" };
      }
    } catch (err) {
      reply = { error: String(err) };
    }
    if (this.session === session) {
      native.gpuiEvent(session, id, "service", JSON.stringify(reply));
    }
  }

  private dispatch(msg: Message): void {
    const id = msg.target;
    try {
      if (msg.kind === "extra" && msg.extra) {
        this.extras?.dispatch(msg.extra, this.getUIContext());
        return;
      }
      if (msg.kind === "windows") {
        const ids = this.windows.getAllWindowIds();
        native.gpuiWindows(this.session, ids);
        const live = new Set<number>(ids);
        for (const watchedId of Array.from(this.watchedWindows.keys())) {
          if (watchedId !== 0 && !live.has(watchedId)) {
            this.unwatchWindow(watchedId);
          }
        }
        for (let i = 0; i < ids.length; i++) {
          this.watchWindow(ids[i]);
        }
      } else if (msg.kind === "window-unwatch") {
        if (msg.window !== 0) {
          this.unwatchWindow(msg.window);
        }
      } else if (msg.request) {
        this.service(id, msg.request);
      } else if (msg.kind === "tray") {
        this.trayTarget = id;
        if (msg.tray) {
          this.tray?.enqueueSet(msg.tray);
        } else {
          this.tray?.enqueueRemove();
        }
      } else if (msg.kind === "speech-start") {
        if (!this.speech) {
          this.emit(id, "speech", { phase: "end", error: "unavailable" });
          return;
        }
        this.speech
          .start(
            id,
            msg.text ?? undefined,
            msg.interim ?? false,
            (event: SpeechReply): void => {
              native.gpuiEvent(this.session, id, "speech", JSON.stringify(event));
            },
          )
          .catch((): void => this.emit(id, "speech", { phase: "end", error: "failed" }));
      } else if (msg.kind === "speech-stop" || msg.kind === "speech-abort") {
        this.speech?.stop(id, msg.kind === "speech-abort");
      } else if (msg.kind === "pick-images") {
        const opts: ImagePickOptions = {
          limit: msg.limit ?? 1,
          maxDimension: msg.maxDimension,
          quality: msg.quality,
          compatible: msg.compatible,
        };
        const session = this.session;
        pickImages(
          this.getContext().abilityContext,
          opts,
          (): boolean => this.session !== session,
          (files: PickedDescriptor[]): void => this.deliverPicked(id, files),
        );
      } else if (msg.kind === "pick-files") {
        const session = this.session;
        pickFiles(
          this.getContext().abilityContext,
          msg.limit ?? 1,
          msg.filters,
          (): boolean => this.session !== session,
          (files: PickedDescriptor[]): void => this.deliverPicked(id, files),
        );
      } else if (msg.kind === "status-bar" && msg.statusBar) {
        this.updateStatusBar(msg.statusBar);
      } else if (msg.kind === "orientations") {
        this.updateOrientations(msg.orientations ?? 0);
      } else if (msg.kind === "window-apply" && msg.windowApply) {
        this.applyWindowSettings(msg.windowApply);
      } else if (msg.kind === "window-move" && msg.windowMove) {
        const win = this.resolveWindow(msg.windowMove.windowId);
        if (win) {
          const ui = this.getWindowUIContext(msg.windowMove.windowId) ?? this.getUIContext();
          const pxX = Math.round(ui.vp2px(msg.windowMove.x));
          const pxY = Math.round(ui.vp2px(msg.windowMove.y));
          win.moveWindowTo(pxX, pxY).catch((): void => {});
        }
      } else if (msg.kind === "window-hide") {
        const win = this.resolveWindow(msg.window);
        if (win) {
          win.minimize().catch((): void => {});
        }
      } else if (msg.kind === "window-park") {
        this.mainParked = true;
        try {
          const mainWin = this.getContext().getWindow();
          this.windows
            .hideAbility(mainWin, this.getContext().abilityContext)
            .catch((): void => {
              try {
                mainWin.minimize().catch((): void => {});
              } catch {}
            });
        } catch {
          try {
            this.getContext().getWindow().minimize().catch((): void => {});
          } catch {}
        }
      } else if (msg.kind === "window-restore") {
        if (msg.window === 0) {
          this.restoreMainWindow();
        } else {
          const win = this.resolveWindow(msg.window);
          if (win) {
            win
              .restore()
              .catch((): Promise<void> => win.showWindow())
              .catch((): void => {});
          }
        }
      } else if (msg.kind === "quit-intercept") {
        this.interceptQuit = msg.interceptQuit ?? false;
      } else if (msg.kind === "quit-reply") {
        const cancel = !(msg.quitApproved ?? false);
        this.resolvePendingQuit(cancel, msg.quitToken);
      } else if (msg.kind === "layout") {
        let slot = this.slots.get(id);
        if (slot && slot.windowId !== msg.window) {
          this.web?.remove([id], this);
          slot.close();
          this.slots.delete(id);
          slot = undefined;
        }
        if (!slot) {
          const root =
            msg.window === 0
              ? this.getContext().getRootFrameNode()
              : this.windows.getComponentRoot(msg.window);
          const ui = this.getWindowUIContext(msg.window);
          if (!root || !ui) {
            this.emit(id, "layout-retry", { attached: false, generation: msg.generation });
            return;
          }
          slot = new Slot(msg.window, root, ui);
          this.slots.set(id, slot);
        }
        slot.layout(msg.rect);
        this.emit(id, "layout-ack", { attached: true, generation: msg.generation });
      } else if (msg.kind === "remove") {
        this.web?.remove([id], this);
        this.slots.get(id)?.close();
        this.slots.delete(id);
      } else if (msg.kind === "clear") {
        this.web?.remove([id], this);
      } else if (msg.mobile) {
        this.slots.get(id)?.updateMobile(this.session, id, msg.mobile, msg.changes ?? []);
      } else if (msg.settings) {
        if (msg.recreate) {
          this.web?.remove([id], this);
        }
        msg.settings.windowId = this.slots.get(id)?.windowId;
        this.web?.update([msg.settings], [], this);
      } else if (msg.command) {
        this.web?.update([], [msg.command], this);
      } else if (msg.schemeResponse) {
        this.web?.schemeResponse(id, msg.schemeResponse);
      } else if (msg.kind === "exit-video") {
        this.slots.get(id)?.player?.onFullscreen?.(false);
      } else if (msg.video) {
        this.slots.get(id)?.video(
          id,
          msg.video,
          this.getContext().abilityContext,
          (phase: string, data: Reply): void => this.emit(id, phase, data),
        );
        const videoSlot = this.slots.get(id);
        const player = videoSlot?.player;
        if (videoSlot && player) {
          player.onFullscreen = (active: boolean): void => {
            if (active) {
              this.slots.forEach((other: Slot): void => {
                if (other !== videoSlot && other.player?.fullscreen) {
                  other.player.onFullscreen?.(false);
                }
              });
            }
            player.fullscreen = active;
            videoSlot.relayout();
            native.gpuiEvent(this.session, id, "video-fullscreen", JSON.stringify({ active: active }));
          };
          if (player.fullscreen && !msg.video.controls) {
            player.onFullscreen(false);
          }
        }
      } else if (msg.kind === "seek") {
        this.slots.get(id)?.player?.seekTo(msg.seconds ?? 0);
      }
    } catch (err) {
      console.error("[NSH] " + msg.kind + " failed " + String(err));
      if (msg.kind === "layout") {
        this.emit(id, "layout-retry", { attached: false, generation: msg.generation });
      }
      this.emit(id, "error", { message: String(err) });
    }
  }
}
