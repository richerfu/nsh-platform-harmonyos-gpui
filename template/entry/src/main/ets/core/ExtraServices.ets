import { common } from "@kit.AbilityKit";
import { UIContext } from "@ohos.arkui.UIContext";
import native from "libnsh_platform_harmonyos_gpui.so";
import { CameraReply, PhotosAccessReply, PhotosRecentReply, PhotosReadReply, SystemReply, SystemRequest } from "./NshRuntimeTypes";
import { startAbilityForResult } from "./NativeExtensions";
import { NativeLocation } from "../features/NativeLocation";
import { NativeCamera, isCameraPickerAvailable } from "../features/NativeCamera";
import { NativePhotos } from "../features/NativePhotos";
import { NativePush } from "../features/NativePush";
import { NativeShare } from "../features/NativeShare";
import { getPlatformProviders, NshShareAnchor } from "../providers/PlatformProviders";

export interface ExtraCommand {
  kind: string;
  openId?: number;
  text?: string;
  limit?: number;
  system?: SystemRequest;
  anchor?: number[];
}

interface ShareErrorCarrier {
  code?: number | string;
  message?: string;
}

function formatShareError(error: Object | undefined | null): string {
  if (error === undefined || error === null) {
    return String(error);
  }
  if (error instanceof Error) {
    const carrier = error as ShareErrorCarrier;
    if (typeof carrier.code === "number" && Number.isFinite(carrier.code) && error.message) {
      return `${carrier.code}: ${error.message}`;
    }
    return error.message || String(error);
  }
  if (typeof error === "object") {
    const carrier = error as ShareErrorCarrier;
    const code =
      typeof carrier.code === "number" && Number.isFinite(carrier.code) ? carrier.code : undefined;
    const message =
      typeof carrier.message === "string" && carrier.message.length > 0
        ? carrier.message
        : undefined;
    if (code !== undefined && message !== undefined) {
      return `${code}: ${message}`;
    }
    if (code !== undefined) {
      return `code ${code}`;
    }
    if (message !== undefined) {
      return message;
    }
  }
  return String(error);
}

export class ExtraServices {
  private abilityContext: common.UIAbilityContext;
  private sessionId: number = 0;
  private closed: boolean = false;
  private camera?: NativeCamera;
  private photos?: NativePhotos;
  private push?: NativePush;
  private location?: NativeLocation;
  private share: NativeShare = new NativeShare();
  private activeShares: Set<number> = new Set();

  constructor(context: common.UIAbilityContext) {
    this.abilityContext = context;
    if (FEATURE_CAMERA) {
      this.camera = new NativeCamera(context);
    }
    if (FEATURE_PUSH) {
      this.push = new NativePush(context);
    }
    if (FEATURE_LOCATION) {
      this.location = new NativeLocation(context);
    }
    if (FEATURE_PHOTOS) {
      this.photos = new NativePhotos(context, (): void => {
        if (!this.closed) {
          native.nshPhotosChangeEvent(this.sessionId);
        }
      }, (asked?: boolean, observing?: boolean): void => {
        if (!this.closed) {
          native.nshPhotosSyncState(this.sessionId, asked, observing);
        }
      });
    }
  }

  capabilities(): string {
    return JSON.stringify({
      cacheDir: this.abilityContext.cacheDir,
      filesDir: this.abilityContext.filesDir,
      camera: this.camera !== undefined && isCameraPickerAvailable(),
      photos: this.photos?.isAvailable() ?? false,
      photosAsked: this.photos?.hasAsked() ?? false,
      location: this.location?.isAvailable() ?? false,
      locationAsked: this.location?.wasAsked() ?? false,
      locationStatus: this.location?.queryStatus(),
      share: getPlatformProviders().share.isAvailable(),
      push: this.push !== undefined && getPlatformProviders().push.isAvailable(),
    });
  }

  private foreground = (active: boolean): void => {
    if (this.closed) {
      return;
    }
    native.gpuiForeground(this.sessionId, active);
    if (active) {
      this.photos?.syncPermissionState();
      this.location?.notifyStatusChanged();
    }
  };

  connect(id: number): void {
    this.sessionId = id;
    this.abilityContext.eventHub.on("nsh.foreground", this.foreground);
    this.location?.observeEnabledChange((enabled: boolean): void => {
      native.nshLocationEnabledEvent(id, enabled);
    });
    this.location?.observeStatusChange((status?: string): void => {
      native.nshLocationStatusEvent(id, status);
    });
  }

  close(): void {
    this.closed = true;
    this.abilityContext.eventHub.off("nsh.foreground", this.foreground);
    this.activeShares.clear();
    this.share.close();
    this.camera?.close();
    this.photos?.close();
    this.location?.close();
    this.push?.close();
  }

  dispatch(command: ExtraCommand, ui: UIContext): void {
    if (command.kind === "push-background-complete") {
      this.push?.completeBackground(command.openId ?? 0, command.text ?? "noData");
      return;
    }
    if (this.closed) {
      return;
    }

    if (command.kind === "ui-task") {
      native.nshRunUiTask(
        this.sessionId,
        command.openId ?? 0,
        ui,
        this.abilityContext.abilityInfo.bundleName,
        this.abilityContext.abilityInfo.moduleName,
      );
      return;
    }
    if (command.kind === "ability-start-for-result") {
      const requestId = command.openId ?? 0;
      startAbilityForResult(
        this.abilityContext,
        command.text ?? "{}",
        (ok: boolean, payload?: string, code?: number, message?: string): void => {
          if (!this.closed) {
            native.nshAbilityResult(this.sessionId, requestId, ok, payload, code, message);
          }
        },
      );
      return;
    }
    if (command.kind === "share-show") {
      const key = command.openId ?? 0;
      const sendReply = (reply: SystemReply): void => {
        if (!this.closed && this.activeShares.delete(key)) {
          try {
            native.nshShareEvent(this.sessionId, key, reply);
          } catch {}
        }
      };
      if (!this.share) {
        if (!this.closed) {
          try {
            native.nshShareEvent(this.sessionId, key, {
              phase: "unavailable",
              error: "this platform has no share sheet",
              code: "ERR_FEATURE_UNAVAILABLE_ON_PLATFORM",
            });
          } catch {}
        }
        return;
      }
      let anchor: NshShareAnchor | undefined = undefined;
      const rect = command.anchor;
      if (rect && rect.length === 4) {
        anchor = { x: rect[0], y: rect[1], width: rect[2], height: rect[3] };
      }
      this.activeShares.add(key);
      this.share
        .show(
          this.abilityContext,
          key,
          command.system ?? { op: "share" },
          (): boolean => !this.closed && this.activeShares.has(key),
          anchor,
        )
        .then((reply: SystemReply): void => sendReply(reply))
        .catch((error: Object): void => {
          const carrier = error as ShareErrorCarrier;
          const numericCode =
            typeof carrier?.code === "number" && Number.isFinite(carrier.code)
              ? carrier.code
              : undefined;
          const stringCode =
            typeof carrier?.code === "string" && carrier.code.length > 0
              ? carrier.code
              : undefined;
          sendReply({
            error: formatShareError(error),
            code:
              stringCode ??
              (numericCode === 801 ? "ERR_FEATURE_UNAVAILABLE_ON_PLATFORM" : "ERR_NSH_HOST_ERROR"),
          });
        });
      return;
    }
    if (command.kind === "share-cancel") {
      const key = command.openId ?? 0;
      this.activeShares.delete(key);
      try {
        this.share?.cancel(key);
      } catch {}
      return;
    }
    if (command.kind === "location-request-permission") {
      const key = command.openId ?? 0;
      if (this.location) {
        this.location
          .requestPermission(
            key,
            (asked: boolean, prompted: boolean, status?: string): void => {
              if (!this.closed) {
                native.nshLocationPermissionEvent(this.sessionId, key, asked, prompted, status);
              }
            },
          )
          .catch((error: Error): void => {
            console.error(`NSH location permission: ${error}`);
            if (!this.closed) {
              native.nshLocationPermissionEvent(
                this.sessionId,
                key,
                this.location?.wasAsked() ?? false,
                false,
                this.location?.queryStatus(),
              );
            }
          });
      } else if (!this.closed) {
        native.nshLocationPermissionEvent(this.sessionId, key, false, false, undefined);
      }
      return;
    }
    if (command.kind === "camera-take-photo") {
      const key = command.openId ?? 0;
      const savePath = command.text ?? "";
      if (this.camera) {
        this.camera
          .takePhoto(
            key,
            savePath,
            (): boolean => this.closed,
            (event: CameraReply): void => {
              if (!this.closed) {
                native.nshCameraEvent(this.sessionId, key, event.phase, event.file, event.error);
              }
            },
          )
          .catch((error: Error) => {
            console.error(`NSH camera takePhoto: ${error}`);
            if (!this.closed) {
              native.nshCameraEvent(this.sessionId, key, "failed", undefined, String(error));
            }
          });
      } else if (!this.closed) {
        native.nshCameraEvent(this.sessionId, key, "unavailable", undefined, undefined);
      }
      return;
    }
    if (command.kind === "camera-cancel") {
      this.camera?.cancel(command.openId ?? 0);
      return;
    }
    if (command.kind === "photos-observe") {
      const observing = this.photos?.observe() ?? false;
      if (!observing && !this.closed) {
        try {
          native.nshPhotosSyncState(this.sessionId, undefined, false);
        } catch {}
      }
      return;
    }
    if (command.kind === "photos-cancel") {
      this.photos?.cancel(command.openId ?? 0);
      return;
    }
    if (command.kind === "photos-request-access") {
      const requestId = command.openId ?? 0;
      if (this.photos) {
        this.photos
          .requestAccess((reply: PhotosAccessReply): void => {
            if (!this.closed) {
              try {
                native.nshPhotosAccessResult(
                  this.sessionId,
                  requestId,
                  reply.granted,
                  reply.asked,
                  reply.observing,
                );
              } catch (error) {
                console.error(`NSH photos access delivery: ${String(error)}`);
                try {
                  native.nshPhotosAccessResult(
                    this.sessionId,
                    requestId,
                    false,
                    this.photos?.hasAsked() ?? false,
                    undefined,
                  );
                } catch {}
              }
            }
          })
          .catch((error: Error): void => {
            console.error(`NSH photos requestAccess: ${error}`);
            if (!this.closed) {
              try {
                native.nshPhotosAccessResult(
                  this.sessionId,
                  requestId,
                  false,
                  this.photos?.hasAsked() ?? false,
                  undefined,
                );
              } catch {}
            }
          });
      } else if (!this.closed) {
        native.nshPhotosAccessResult(this.sessionId, requestId, false, false, undefined);
      }
      return;
    }
    if (command.kind === "photos-recent") {
      const requestId = command.openId ?? 0;
      const limit = command.limit ?? 30;
      if (this.photos) {
        this.photos
          .recent(requestId, limit, (reply: PhotosRecentReply): void => {
            if (!this.closed) {
              try {
                native.nshPhotosRecentResult(
                  this.sessionId,
                  requestId,
                  reply.assets,
                  reply.errorCode,
                  reply.errorKind,
                  reply.errorMessage,
                );
              } catch (error) {
                console.error(`NSH photos recent delivery: ${String(error)}`);
                try {
                  native.nshPhotosRecentResult(
                    this.sessionId,
                    requestId,
                    undefined,
                    undefined,
                    "failed",
                    String(error),
                  );
                } catch {}
              }
            }
          })
          .catch((error: Error): void => {
            console.error(`NSH photos recent: ${error}`);
            if (!this.closed) {
              try {
                native.nshPhotosRecentResult(
                  this.sessionId,
                  requestId,
                  undefined,
                  undefined,
                  "failed",
                  String(error),
                );
              } catch {}
            }
          });
      } else if (!this.closed) {
        native.nshPhotosRecentResult(
          this.sessionId,
          requestId,
          undefined,
          undefined,
          "unavailable",
          "there is no photo library to read here",
        );
      }
      return;
    }
    if (command.kind === "photos-thumbnail") {
      const requestId = command.openId ?? 0;
      const id = command.text ?? "";
      const maxDim = command.limit ?? 256;
      if (this.photos) {
        this.photos
          .thumbnail(requestId, id, maxDim, (reply: PhotosReadReply): void => {
            if (!this.closed) {
              try {
                native.nshPhotosReadResult(this.sessionId, requestId, reply);
              } catch (error) {
                console.error(`NSH photos thumbnail delivery: ${String(error)}`);
                try {
                  native.nshPhotosReadResult(this.sessionId, requestId, {
                    errorKind: "failed",
                    errorMessage: String(error),
                  });
                } catch {}
              }
            }
          })
          .catch((error: Error): void => {
            console.error(`NSH photos thumbnail: ${error}`);
            if (!this.closed) {
              try {
                native.nshPhotosReadResult(this.sessionId, requestId, {
                  errorKind: "failed",
                  errorMessage: String(error),
                });
              } catch {}
            }
          });
      } else if (!this.closed) {
        native.nshPhotosReadResult(this.sessionId, requestId, {
          errorKind: "unavailable",
          errorMessage: "there is no photo library to read here",
        });
      }
      return;
    }
    if (command.kind === "photos-load") {
      const requestId = command.openId ?? 0;
      const id = command.text ?? "";
      if (this.photos) {
        this.photos
          .load(requestId, id, (reply: PhotosReadReply): void => {
            if (!this.closed) {
              try {
                native.nshPhotosReadResult(this.sessionId, requestId, reply);
              } catch (error) {
                console.error(`NSH photos load delivery: ${String(error)}`);
                try {
                  native.nshPhotosReadResult(this.sessionId, requestId, {
                    errorKind: "failed",
                    errorMessage: String(error),
                  });
                } catch {}
              }
            }
          })
          .catch((error: Error): void => {
            console.error(`NSH photos load: ${error}`);
            if (!this.closed) {
              try {
                native.nshPhotosReadResult(this.sessionId, requestId, {
                  errorKind: "failed",
                  errorMessage: String(error),
                });
              } catch {}
            }
          });
      } else if (!this.closed) {
        native.nshPhotosReadResult(this.sessionId, requestId, {
          errorKind: "unavailable",
          errorMessage: "there is no photo library to read here",
        });
      }
      return;
    }
    if (command.kind === "push-register") {
      if (this.push) {
        this.push
          .register()
          .catch((error: Error) => console.error(`NSH push register: ${error}`));
      } else if (!this.closed) {
        try {
          native.nshPushEvent({
            kind: "registration-error",
            error: "push service is unavailable",
          });
        } catch {}
      }
      return;
    }
  }
}
