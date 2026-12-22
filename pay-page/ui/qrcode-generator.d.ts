// Only the matrix API is needed. Keep offline type checks independent of the encoder.
declare module "qrcode-generator" {
  export default function qrcode(version: 0, correction: "M"): import("./qr.ts").Matrix & {
    addData(text: string, mode: "Byte"): void;
    make(): void;
  };
}
