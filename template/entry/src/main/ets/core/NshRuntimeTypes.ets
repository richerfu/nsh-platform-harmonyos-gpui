import { common } from "@kit.AbilityKit";
import { deviceInfo } from "@kit.BasicServicesKit";
import { FrameNode } from "@ohos.arkui.node";
import { UIContext } from "@ohos.arkui.UIContext";
import { type WireMenuItem } from "../desktop/DesktopMenuUtils";

export interface WebSettings {
  sharedCookies: boolean;
  clearCookies: boolean;
  targetId: number;
  windowId?: number | null;
  url?: string | null;
  html?: string | null;
  htmlBaseUrl?: string | null;
  loadGeneration: number;
  javaScriptEnabled: boolean;
  scrollEnabled: boolean;
  zoomable: boolean;
  userAgent?: string | null;
  injectedJavascript?: string | null;
  documentStartScript: string;
  urlSchemes: string[];
}

export interface WebHeader {
  headerKey: string;
  headerValue: string;
}

export interface WebCommand {
  targetId: number;
  kind: string;
  url?: string | null;
  headers?: WebHeader[] | null;
  script?: string | null;
  x?: number | null;
  y?: number | null;
  requestId?: string | null;
  downloadId?: string | null;
  path?: string | null;
}

export interface WebSchemeResponse {
  reqId: number;
  status: number;
  statusText: string;
  mimeType: string;
  headers: WebHeader[];
  bodyBase64: string;
}

export interface WebDownloadPayload {
  state: string;
  id: string;
  filename: string;
  path: string;
  bytes: number;
  mimeType?: string;
  method?: string;
  requestId?: string;
  ok?: boolean;
  errorCode?: string;
}

export interface WebEventPayload {
  targetId: number;
  phase: string;
  url: string;
  title: string;
  loading: boolean;
  canGoBack: boolean;
  canGoForward: boolean;
  message?: string;
  code?: number;
  download?: WebDownloadPayload;
  x?: number;
  y?: number;
  reqId?: number;
  method?: string;
  range?: string;
}

export interface SystemReply {
  has?: boolean;
  denied?: boolean;
  text?: string;
  html?: string;
  uri?: string;
  width?: number;
  height?: number;
  tooLarge?: number;
  files?: string;
  pastedFiles?: string;
  permission?: string;
  shown?: boolean;
  opened?: boolean;
  pressed?: string;
  error?: string;
  code?: string;
  phase?: string;
  final?: boolean;
}

export interface SystemRequest {
  op: string;
  paths?: string[];
  text?: string;
  html?: string;
  uri?: string;
  name?: string;
  title?: string;
  body?: string;
  silent?: boolean;
  count?: number;
  maxBytes?: number;
  ask?: boolean;
  lang?: string;
  interim?: boolean;
  ephemeral?: boolean;
  contents?: string;
}

export interface SpeechReply extends SystemReply {
  phase: string;
  text?: string;
  final?: boolean;
  error?: string;
}

export interface ClipboardReply extends SystemReply {
  has?: boolean;
  denied?: boolean;
  text?: string;
  html?: string;
  uri?: string;
  width?: number;
  height?: number;
  tooLarge?: number;
  files?: string;
  pastedFiles?: string;
}

export interface ExtractedPasteData {
  text: string;
  html?: string;
  files?: string;
  pastedFiles?: string;
  image?: string;
  tooLarge?: number;
}

export interface NotificationReply extends SystemReply {
  permission?: string;
  shown?: boolean;
  pressed?: string;
}

export interface PickedDescriptor {
  fd: number;
  name: string;
  mime?: string;
  width?: number;
  height?: number;
}

export interface ImagePickOptions {
  limit: number;
  maxDimension?: number;
  quality?: number;
  compatible?: boolean;
}

export interface WireTrayIcon {
  format: string;
  width?: number;
  height?: number;
  whiteBase64?: string;
  blackBase64?: string;
  dataBase64?: string;
}

export interface TrayCommand {
  title?: string;
  tooltip?: string;
  click?: number;
  icon?: WireTrayIcon;
  items?: WireMenuItem[];
}

export interface NativeTrayHost {
  isClosed: () => boolean;
  isMainParked: () => boolean;
  showMainWindow: () => void;
  onRightMenuWillSelect: () => void;
  runForTrayRemoval: (
    remove: (retryOnBackground: boolean) => Promise<void>,
  ) => Promise<void>;
  emit: (kind: string, payload: string) => void;
}

export interface NshWebContext {
  isActive(): boolean;
  getUIContext(): UIContext;
  getUIContextFor?(componentId: string): UIContext;
  getWindowUIContext?(windowId: number): UIContext | undefined;
  attachNativeNode(targetId: number, content: FrameNode | null): boolean;
  retireNativeNode(targetId: number): boolean;
  webControllerAttached(targetId: number, nativeTag: string): boolean;
  webNavigate(targetId: number, url: string): boolean;
  webDownloadAllowed(targetId: number, url: string): boolean;
  webMediaAllowed?(targetId: number, kind: string): boolean;
  webEvent(event: WebEventPayload): boolean;
  webScriptResult?(targetId: number, request: number, text?: string): void;
  webEvaluation?(targetId: number, key: string, text: string): void;
  webMessage?(targetId: number, data: string): void;
}

export interface WebViewsDriver {
  remove(ids: number[], context: NshWebContext): void;
  update(states: WebSettings[], commands: WebCommand[], context: NshWebContext): void;
  schemeResponse(targetId: number, response: WebSchemeResponse): void;
  dispose(context: NshWebContext): void;
}

export interface ShareDriver {
  show(
    context: common.UIAbilityContext,
    key: number,
    request: SystemRequest,
    live: () => boolean,
  ): Promise<SystemReply>;
  cancel(key: number): void;
  close(): void;
}

export interface SpeechDriver {
  start(
    key: number,
    language: string | undefined,
    interim: boolean,
    reply: (event: SpeechReply) => void,
  ): Promise<void>;
  stop(key: number, abort: boolean): Promise<void>;
  close(): void;
}

export interface TrayDriver {
  isAdded(): boolean;
  settled(): Promise<void>;
  enqueueSet(cmd: TrayCommand): void;
  enqueueRemove(): void;
  removeSync(): void;
}

export interface ClipboardDriver {
  writeTextHtml(text: string, html?: string): Promise<boolean>;
  hasType(kind: string): boolean;
  execute(
    key: number,
    op: string,
    live: () => boolean,
    maxBytes?: number,
  ): Promise<ClipboardReply>;
  cancel(key: number): void;
  close(): void;
}

export interface NotificationsDriver {
  permission(ask: boolean): Promise<NotificationReply>;
  show(name: string, title: string, body: string, silent: boolean): Promise<NotificationReply>;
  cancel(name: string): Promise<void>;
  cancelAll(): Promise<void>;
  badge(count: number): Promise<void>;
  listen(listener?: (reply: NotificationReply) => void): void;
  close(): void;
}

export function supportsFolderSelection(): boolean {
  try {
    const deviceType = (deviceInfo.deviceType ?? "").trim().toLowerCase();
    if (deviceType !== "2in1" && deviceType !== "pc" && deviceType !== "desktop") {
      return false;
    }
    return canIUse("SystemCapability.FileManagement.UserFileService.FolderSelection");
  } catch {
    return false;
  }
}


export interface CameraReply {
  phase: string;
  file?: PickedDescriptor;
  error?: string;
}

export interface PhotosAccessReply {
  granted: boolean;
  asked: boolean;
  observing?: boolean;
}

export interface PhotosAssetItem {
  id: string;
  width: number;
  height: number;
  orientation: number;
}

export interface PhotosRecentReply {
  assets?: PhotosAssetItem[];
  errorCode?: number;
  errorKind?: string;
  errorMessage?: string;
}

export interface PhotosReadReply {
  bytes?: Uint8Array;
  fd?: number;
  name?: string;
  width?: number;
  height?: number;
  errorCode?: number;
  errorKind?: string;
  errorMessage?: string;
}

export interface PushEventPayload {
  kind: string;
  token?: string;
  id?: string;
  threadId?: string;
  payload?: string;
  error?: string;
}

export interface PushEventReply {
  banner: boolean;
  list: boolean;
  sound: boolean;
  badge: boolean;
  completionId?: number;
}

export interface LocationDriver {
  isAvailable(): boolean;
  wasAsked(): boolean;
  queryStatus(): string | undefined;
  observeEnabledChange(onChange: (enabled: boolean) => void): void;
  observeStatusChange?(onChange: (status?: string) => void): void;
  requestPermission(
    key: number,
    reply: (asked: boolean, prompted: boolean, status?: string) => void,
  ): Promise<void>;
  close(): void;
}

export interface CameraDriver {
  takePhoto(
    key: number,
    savePath: string,
    isClosed: () => boolean,
    reply: (event: CameraReply) => void,
  ): Promise<void>;
  cancel(key: number): void;
  close(): void;
}

export interface PhotosDriver {
  isAvailable(): boolean;
  hasAsked(): boolean;
  observe(): boolean;
  syncPermissionState(): void;
  cancel(requestId: number): void;
  requestAccess(reply: (result: PhotosAccessReply) => void): Promise<void>;
  recent(
    requestId: number,
    limit: number,
    reply: (result: PhotosRecentReply) => void,
  ): Promise<void>;
  thumbnail(
    requestId: number,
    id: string,
    maxDimension: number,
    reply: (result: PhotosReadReply) => void,
  ): Promise<void>;
  load(requestId: number, id: string, reply: (result: PhotosReadReply) => void): Promise<void>;
  close(): void;
}

export interface PushDriver {
  register(): Promise<void>;
  completeBackground(completionId: number, result: string): void;
  close(): void;
}
