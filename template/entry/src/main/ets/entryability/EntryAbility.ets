import { onAbilityWant } from "../core/NativeExtensions";
import { onPushAbilityCreate } from "../features/NativePush";
import AbilityConstant from "@ohos.app.ability.AbilityConstant";
import { Configuration } from "@ohos.app.ability.Configuration";
import Want from "@ohos.app.ability.Want";
import {
  NativeHost,
  onNativePrepareToTerminateAsync,
  onSharedFilesWant,
} from "../pages/NativeHost";
import { onNotificationWant } from "../features/NativeNotifications";
import { LazyPlugin, NativeAbility } from "@ohos-rs/ability";
import { AppControlPlugin } from "@ohos-rs/ability-plugin-app-control";
import { ClipboardPlugin } from "@ohos-rs/ability-plugin-clipboard";
import { FilesPlugin } from "@ohos-rs/ability-plugin-files";
import { MenuPlugin } from "@ohos-rs/ability-plugin-menu";
import { NotificationPlugin } from "@ohos-rs/ability-plugin-notification";
import { SystemStatePlugin } from "@ohos-rs/ability-plugin-system-state";
import { UrlPlugin } from "@ohos-rs/ability-plugin-url";
import { WindowPlugin } from "@ohos-rs/ability-plugin-window";

export default class EntryAbility extends NativeAbility {
  public moduleName: string = "nsh_platform_harmonyos_gpui";
  public loadMode: "async" | "sync" = "sync";
  public defaultPage: boolean = true;
  public bridgePlugins = [
    new LazyPlugin(() => new NativeHost()),
    new LazyPlugin(() => new AppControlPlugin()),
    new LazyPlugin(() => new ClipboardPlugin()),
    new LazyPlugin(() => new FilesPlugin()),
    new LazyPlugin(() => new MenuPlugin()),
    new LazyPlugin(() => new NotificationPlugin({ scheme: "gpui-notification" })),
    new LazyPlugin(() => new SystemStatePlugin()),
    new LazyPlugin(() => new UrlPlugin()),
    new LazyPlugin(() => new WindowPlugin()),
  ];

  onCreate(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    const devUrl = want.parameters?.["nsh.devUrl"];
    if (typeof devUrl === "string" && devUrl.length > 0) {
      AppStorage.setOrCreate("nsh.devUrl", devUrl);
    }
    onAbilityWant(want, "create");
    if (FEATURE_PUSH) {
      onPushAbilityCreate(this);
    }
    onNotificationWant(want, this.context);
    onSharedFilesWant(want, this.context);
    super.onCreate(want, launchParam);
  }

  onNewWant(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    const devUrl = want.parameters?.["nsh.devUrl"];
    if (typeof devUrl === "string" && devUrl.length > 0) {
      AppStorage.setOrCreate("nsh.devUrl", devUrl);
      this.context.eventHub.emit("nsh.devUrl", devUrl);
    }
    onAbilityWant(want, "new-want");
    const isNotification = onNotificationWant(want, this.context);
    const hasSharedFiles = onSharedFilesWant(want, this.context);
    if (!isNotification && !hasSharedFiles) {
      this.context.eventHub.emit("nsh.reopen");
    }
    super.onNewWant(want, launchParam);
  }

  onForeground(): void {
    super.onForeground();
    this.context.eventHub.emit("nsh.foreground", true);
  }

  onBackground(): void {
    this.context.eventHub.emit("nsh.foreground", false);
    super.onBackground();
  }

  onConfigurationUpdate(newConfig: Configuration): void {
    super.onConfigurationUpdate(newConfig);
    this.context.eventHub.emit("nsh.configUpdate", newConfig);
  }

  onPrepareToTerminateAsync(): Promise<boolean> {
    const intercepted = onNativePrepareToTerminateAsync();
    if (intercepted !== null) {
      return intercepted;
    }
    return super.onPrepareToTerminateAsync();
  }
}
