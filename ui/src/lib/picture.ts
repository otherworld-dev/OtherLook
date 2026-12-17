// Pictures put into signatures and templates are embedded in the HTML, and those are carried
// by settings sync (64 KiB an item), so they are scaled down and kept small.

export const PICTURE_TYPES = "image/png,image/jpeg,image/gif";

/** The largest embedded picture, as the length of its data URI. */
export const MAX_PICTURE_BYTES = 20 * 1024;

/** A picture file scaled to at most `maxWidth` pixels wide as a data URI of at most
 *  `maxBytes` characters: PNG when that fits, else JPEG at falling quality. SVG and other
 *  types are refused (SVG can carry script, and many mail programs don't show it). */
export async function scalePicture(file: File, maxWidth: number, maxBytes = MAX_PICTURE_BYTES): Promise<string> {
  if (!PICTURE_TYPES.split(",").includes(file.type)) throw new Error("Choose a PNG, JPEG or GIF picture.");
  let bitmap: ImageBitmap;
  try {
    bitmap = await createImageBitmap(file);
  } catch {
    throw new Error("That picture couldn't be read.");
  }
  const width = Math.max(1, Math.min(maxWidth, bitmap.width));
  const height = Math.max(1, Math.round((bitmap.height * width) / bitmap.width));
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d")!;
  ctx.drawImage(bitmap, 0, 0, width, height);
  bitmap.close();

  if (file.type !== "image/jpeg") {
    const png = canvas.toDataURL("image/png");
    if (png.length <= maxBytes) return png;
  }
  // JPEG has no transparency: put the picture on white first.
  const flat = document.createElement("canvas");
  flat.width = width;
  flat.height = height;
  const fctx = flat.getContext("2d")!;
  fctx.fillStyle = "#ffffff";
  fctx.fillRect(0, 0, width, height);
  fctx.drawImage(canvas, 0, 0);
  for (let q = 0.9; q >= 0.45; q -= 0.1) {
    const jpeg = flat.toDataURL("image/jpeg", q);
    if (jpeg.length <= maxBytes) return jpeg;
  }
  throw new Error("That picture is too big even after shrinking it. Try a smaller one.");
}

/** Asks for a picture file; null if none was chosen. */
export function pickPictureFile(): Promise<File | null> {
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = PICTURE_TYPES;
    input.onchange = () => resolve(input.files?.[0] ?? null);
    input.oncancel = () => resolve(null);
    input.click();
  });
}
