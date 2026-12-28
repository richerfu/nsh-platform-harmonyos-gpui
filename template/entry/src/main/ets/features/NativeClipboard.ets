import { fileIo as fs } from "@kit.CoreFileKit";
import pasteboard from "@ohos.pasteboard";
import image from "@ohos.multimedia.image";
import util from "@ohos.util";
import { ComponentContent } from "@ohos.arkui.node";
import { UIContext } from "@ohos.arkui.UIContext";
import { ClipboardDriver, ClipboardReply, ExtractedPasteData } from "../core/NshRuntimeTypes";

export { ClipboardReply, ExtractedPasteData };

const MAX_IMAGE_BYTES = 48 * 1024 * 1024;

class PasteCancelledError extends Error {
  constructor() {
    super("paste cancelled");
  }
}

async function readRecordMimeText(
  record: pasteboard.PasteDataRecord,
  mimeType: string,
): Promise<string | undefined> {
  try {
    const valid = record.getValidTypes([mimeType]);
    if (!valid.includes(mimeType)) {
      return undefined;
    }
    const value = await record.getData(mimeType);
    return typeof value === "string" && value.length > 0 ? value : undefined;
  } catch {
    return undefined;
  }
}

export async function extractPasteData(
  data: pasteboard.PasteData,
  maxBytes?: number,
): Promise<ExtractedPasteData> {
  const imageLimit =
    maxBytes !== undefined && maxBytes >= 0
      ? Math.min(maxBytes, MAX_IMAGE_BYTES)
      : MAX_IMAGE_BYTES;
  let text = "";
  let html: string | undefined;
  const uris: string[] = [];
  try {
    const count = data.getRecordCount();
    for (let i = 0; i < count; i++) {
      const record = data.getRecord(i);
      if (record.uri && record.uri.startsWith("file:")) {
        uris.push(record.uri);
        continue;
      }
      if (text.length === 0) {
        if (record.plainText && record.plainText.length > 0) {
          text = record.plainText;
        } else {
          const fallbackText = await readRecordMimeText(record, pasteboard.MIMETYPE_TEXT_PLAIN);
          if (fallbackText !== undefined) {
            text = fallbackText;
          }
        }
      }
      if (!html) {
        if (record.htmlText && record.htmlText.length > 0) {
          html = record.htmlText;
        } else {
          html = await readRecordMimeText(record, pasteboard.MIMETYPE_TEXT_HTML);
        }
      }
    }
  } catch {}
  if (uris.length === 0 && text.length === 0) {
    try {
      text = data.getPrimaryText() ?? "";
    } catch {}
  }
  if (uris.length === 0 && !html) {
    try {
      const primaryHtml = data.getPrimaryHtml();
      if (primaryHtml && primaryHtml.length > 0) {
        html = primaryHtml;
      }
    } catch {}
  }
  const files = uris.length > 0 ? uris.join("\n") : undefined;
  let imgUri: string | undefined;
  let tooLarge: number | undefined;
  try {
    const pixels = data.getPrimaryPixelMap();
    if (pixels) {
      const packer = image.createImagePacker();
      try {
        const bytes = await packer.packToData(pixels, { format: "image/png", quality: 100 });
        if (bytes.byteLength > 0) {
          if (bytes.byteLength <= imageLimit) {
            imgUri = `data:image/png;base64,${new util.Base64Helper().encodeToStringSync(new Uint8Array(bytes))}`;
          } else {
            tooLarge = bytes.byteLength;
          }
        }
      } finally {
        packer.release();
        pixels.release();
      }
    }
  } catch {}
  return { text, html, files, image: imgUri, tooLarge };
}

class PasteRequest {
  read: () => void;
  constructor(read: () => void) {
    this.read = read;
  }
}

@Builder
function pastePrompt(request: PasteRequest) {
  Column({ space: 16 }) {
    Text("Paste from clipboard").fontSize(20);
    PasteButton({
      icon: PasteIconStyle.LINES,
      text: PasteDescription.PASTE,
      buttonType: ButtonType.Capsule,
    }).onClick((_event: ClickEvent, result: PasteButtonOnClickResult) => {
      if (result === PasteButtonOnClickResult.SUCCESS) {
        request.read();
      }
    });
  }
  .padding(24)
  .backgroundColor($r("sys.color.ohos_id_color_dialog_bg"))
  .borderRadius(24);
}

export class NativeClipboard implements ClipboardDriver {
  private readonly ui: UIContext;
  private prompt?: ComponentContent<PasteRequest>;
  private dismiss?: () => void;
  private reading?: number;
  private reads: Promise<void> = Promise.resolve();
  private closed: boolean = false;

  constructor(ui: UIContext) {
    this.ui = ui;
  }

  async writeTextHtml(text: string, html?: string): Promise<boolean> {
    try {
      const board = pasteboard.getSystemPasteboard();
      let data: pasteboard.PasteData;
      if (html !== undefined && html.length > 0) {
        const entries: Record<string, pasteboard.ValueType> = {};
        entries[pasteboard.MIMETYPE_TEXT_PLAIN] = text;
        entries[pasteboard.MIMETYPE_TEXT_HTML] = html;
        data = pasteboard.createData(entries);
      } else {
        data = pasteboard.createData(pasteboard.MIMETYPE_TEXT_PLAIN, text);
      }
      await board.setData(data);
      return true;
    } catch (error) {
      console.warn(`[NSH] pasteboard writeTextHtml failed: ${String(error)}`);
      return false;
    }
  }

  hasType(kind: string): boolean {
    try {
      const board = pasteboard.getSystemPasteboard();
      if (kind === "image") {
        return board.hasDataType(pasteboard.MIMETYPE_PIXELMAP);
      }
      if (kind === "files") {
        return board.hasDataType(pasteboard.MIMETYPE_TEXT_URI);
      }
      if (kind === "any") {
        return board.hasDataSync();
      }
      return (
        board.hasDataType(pasteboard.MIMETYPE_TEXT_PLAIN) ||
        board.hasDataType(pasteboard.MIMETYPE_TEXT_HTML)
      );
    } catch {
      return false;
    }
  }

  private async read(): Promise<pasteboard.PasteData> {
    const board = pasteboard.getSystemPasteboard();
    try {
      const data = await board.getData();
      if (data.getRecordCount() > 0 || !board.hasDataSync()) {
        return data;
      }
      throw new Error("clipboard access requires the paste action");
    } catch {
      if (this.closed) {
        throw new Error("clipboard owner is closed");
      }
      return new Promise<pasteboard.PasteData>((resolve, reject) => {
        let settled = false;
        const finish = (): void => {
          const prompt = this.prompt;
          this.prompt = undefined;
          this.dismiss = undefined;
          if (prompt) {
            this.ui
              .getPromptAction()
              .closeCustomDialog(prompt)
              .finally((): void => prompt.dispose());
          }
        };
        this.dismiss = (): void => {
          if (!settled) {
            settled = true;
            reject(new PasteCancelledError());
            finish();
          }
        };
        const request = new PasteRequest((): void => {
          if (settled) {
            return;
          }
          const result = board.getData();
          settled = true;
          result.then(resolve, reject).finally(finish);
        });
        this.prompt = new ComponentContent<PasteRequest>(
          this.ui,
          wrapBuilder(pastePrompt),
          request,
        );
        this.ui
          .getPromptAction()
          .openCustomDialog(this.prompt, {
            autoCancel: true,
            onWillDismiss: (): void => this.dismiss?.(),
          })
          .catch((error: Error): void => {
            if (!settled) {
              settled = true;
              reject(error);
              finish();
            }
          });
      });
    }
  }

  async execute(
    key: number,
    op: string,
    live: () => boolean,
    maxBytes?: number,
  ): Promise<ClipboardReply> {
    if (this.closed) {
      throw new Error("clipboard owner is closed");
    }
    const board = pasteboard.getSystemPasteboard();
    if (op === "clipboard-has-text") {
      try {
        return {
          has:
            board.hasDataType(pasteboard.MIMETYPE_TEXT_PLAIN) ||
            board.hasDataType(pasteboard.MIMETYPE_TEXT_HTML),
        };
      } catch {
        return { has: false, denied: true };
      }
    }
    if (op === "clipboard-has-html") {
      try {
        return { has: board.hasDataType(pasteboard.MIMETYPE_TEXT_HTML) };
      } catch {
        return { has: false, denied: true };
      }
    }
    if (op === "clipboard-has-image") {
      try {
        return { has: board.hasDataType(pasteboard.MIMETYPE_PIXELMAP) };
      } catch {
        return { has: false, denied: true };
      }
    }
    const type =
      op === "clipboard-image"
        ? pasteboard.MIMETYPE_PIXELMAP
        : op === "clipboard-files"
          ? pasteboard.MIMETYPE_TEXT_URI
          : pasteboard.MIMETYPE_TEXT_PLAIN;
    let has = true;
    try {
      has =
        op === "clipboard-paste"
          ? board.hasDataSync()
          : op === "clipboard-read"
            ? board.hasDataType(pasteboard.MIMETYPE_TEXT_PLAIN) ||
              board.hasDataType(pasteboard.MIMETYPE_TEXT_HTML)
            : board.hasDataType(type);
    } catch {
      // Querying pasteboard metadata without READ_PASTEBOARD can throw; fall
      // through to `read()` which presents the PasteButton confirmation flow.
      has = true;
    }
    if (!has) {
      return { has: false };
    }
    let reply: ClipboardReply = { has: false };
    let failure: Error | undefined;
    const work = this.reads.then(async (): Promise<void> => {
      try {
        if (this.closed || !live()) {
          throw new Error("clipboard request cancelled");
        }
        this.reading = key;
        const data = await this.read();
        if (op === "clipboard-paste") {
          const rich = await extractPasteData(data, maxBytes);
          reply = {
            has:
              rich.text.length > 0 ||
              rich.html !== undefined ||
              rich.files !== undefined ||
              rich.image !== undefined ||
              rich.tooLarge !== undefined,
            text: rich.text,
            html: rich.html,
            files: rich.files,
            uri: rich.image,
            tooLarge: rich.tooLarge,
          };
        } else if (op === "clipboard-read") {
          const rich = await extractPasteData(data, maxBytes);
          const hasText = rich.text.length > 0 || rich.html !== undefined || data.hasType(type);
          reply = { has: hasText, text: rich.text, html: rich.html };
        } else if (op === "clipboard-files") {
          const files: string[] = [];
          for (let i = 0; i < data.getRecordCount(); i++) {
            const uri = data.getRecord(i).uri;
            if (uri?.startsWith("file:")) {
              files.push(uri);
            }
          }
          reply = { has: files.length > 0, files: files.join("\n") };
        } else {
          const pixels = data.getPrimaryPixelMap();
          if (!pixels) {
            reply = { has: false };
            return;
          }
          const packer = image.createImagePacker();
          try {
            const info = await pixels.getImageInfo();
            const bytes = await packer.packToData(pixels, { format: "image/png", quality: 100 });
            reply =
              bytes.byteLength > MAX_IMAGE_BYTES
                ? { has: true, tooLarge: bytes.byteLength }
                : {
                    has: true,
                    uri: `data:image/png;base64,${new util.Base64Helper().encodeToStringSync(new Uint8Array(bytes))}`,
                    width: info.size.width,
                    height: info.size.height,
                  };
          } finally {
            packer.release();
            pixels.release();
          }
        }
      } catch (error) {
        if (error instanceof PasteCancelledError) {
          reply = { has: false, denied: true };
        } else {
          failure = new Error(String(error));
        }
      } finally {
        this.reading = undefined;
      }
    });
    this.reads = work;
    await work;
    if (failure) {
      throw failure;
    }
    return reply;
  }

  cancel(key: number): void {
    if (this.reading === key) {
      this.dismiss?.();
    }
  }

  close(): void {
    this.closed = true;
    this.dismiss?.();
  }
}

export function closeFdSafe(fd: number): void {
  try {
    fs.closeSync(fd);
  } catch {}
}
