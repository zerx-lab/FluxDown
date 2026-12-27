import { describe, expect, open, test } from "nsh/test";

const LONG = "Benachrichtigungseinstellungen öffnen";
const PARTS = [
  { name: "Banner", title: "Banner-Titel", text: "Banner" },
  { name: "EmptyState", title: "Leer-Titel", text: "Leer" },
  { name: "Section", title: "Abschnitt-Titel", text: "Abschnitt" },
  { name: "SectionHeader", title: "Kopf-Titel", text: "Kopf" },
  { name: "Toast", title: "Hinweis: Der Host antwortet nicht.", text: "Hinweis" },
];

describe("动作文字很长时不超出屏幕，也不挤没标题", () => {
  for (const { width, fontScale } of [{ width: 320, fontScale: 1 }, { width: 320, fontScale: 1.6 }, { width: 390, fontScale: 1.6 }]) {
    test(`${width} 宽，字号 ${fontScale}`, async () => {
      const app = await open("./fixtures/actions.tsx", { width, height: 1800, fontScale });
      for (const { name, title, text } of PARTS) {
        const button = app.layout(`role:button[${text} ${LONG}]`);
        const label = app.layout(`text:${text} ${LONG}`);
        const heading = app.layout(`text:${title}`);
        if (button === null || label === null || heading === null) throw new Error(`${name} 的动作或标题没有画出来`);
        expect({ name, inside: button.x >= 0 && button.x + button.width <= width }).toEqual({ name, inside: true });
        expect({ name, inside: label.x >= button.x && label.x + label.width <= button.x + button.width }).toEqual({ name, inside: true });
        expect({ name, readable: heading.width >= 60 }).toEqual({ name, readable: true });
      }
    });
  }
});
