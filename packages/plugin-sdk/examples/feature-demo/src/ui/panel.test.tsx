// `nsh test src/ui`：在手机宽度上走一遍添加、改名、删除。`main.js` 的函数用内存代替。
import { expect, open, test } from "nsh/test";

interface Note {
  id: string;
  title: string;
  tag: string;
  pinned: boolean;
}

test("手机宽度上添加、改名、删除一条", async () => {
  let notes: Note[] = [];
  const app = await open("./panel.tsx", {
    width: 360,
    platform: "android",
    host: {
      params: {
        mode: "app",
        identity: "fluxdown@feature-demo",
        view: "nsh-panel",
        taskId: null,
        locale: "en",
        theme: { revision: 1, dark: false, tokens: {} },
        closable: false,
        routes: [],
        privileged: true,
      },
      handlers: {
        "fluxdown.invoke": (data: unknown) => {
          const { name, args } = data as { name: string; args: never };
          if (name === "notesAdd") notes = [...notes, { ...(args as Omit<Note, "id">), id: String(notes.length + 1) }];
          if (name === "notesRename") {
            const { id, title } = args as Note;
            notes = notes.map((note) => (note.id === id ? { ...note, title } : note));
          }
          if (name === "notesRemove") notes = notes.filter((note) => note.id !== args);
          return notes;
        },
      },
    },
  });

  await app.waitFor("Nothing here yet");
  await app.type("id:title", "NSH guide");
  await app.press("Add");
  await app.waitFor("NSH guide");
  // 触屏上的行内按钮不低于 44。
  expect(app.layout("Rename")!.height).toBeGreaterThanOrEqual(44);

  await app.press("Rename");
  await app.clear("id:rename");
  await app.type("id:rename", "NSH reference");
  await app.press("Save");
  await app.waitFor("NSH reference");

  await app.press("Delete");
  await app.waitFor('Delete "NSH reference"?');
  await app.press("id:confirm-remove");
  await app.waitFor("Nothing here yet");
});
