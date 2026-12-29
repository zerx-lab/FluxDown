import { expect, test } from "nsh/test";
import { type HostStorage, Storage } from "../../src/gpui/storage";

function hostStore(initial: [string, string][] = []) {
  const map = new Map(initial);
  const store: HostStorage = {
    get length() {
      return map.size;
    },
    key: (index) => [...map.keys()][index] ?? null,
    getItem: (key) => map.get(key) ?? null,
    setItem: (key, value) => {
      if (value.length > 8) throw new Error("over the limit");
      map.set(key, value);
    },
    removeItem: (key) => void map.delete(key),
  };
  return { map, store };
}

test("script storage survives reopening and leaves the plugin's NSH keys alone", () => {
  const { map, store } = hostStore([["nsh:probe@x:opens", "7"]]);
  const first = new Storage(store);
  expect(first.length).toBe(0);
  first.setItem("a", "1");
  first.setItem("b", "2");
  first.removeItem("b");

  const second = new Storage(store);
  expect(second.length).toBe(1);
  expect(second.key(0)).toBe("a");
  expect(second.getItem("a")).toBe("1");
  second.clear();
  expect([...map.keys()]).toEqual(["nsh:probe@x:opens"]);
});

test("a write the host refuses throws and keeps the old value", () => {
  const { store } = hostStore();
  const storage = new Storage(store);
  storage.setItem("a", "old");
  expect(() => storage.setItem("a", "far too long")).toThrow("over the limit");
  expect(storage.getItem("a")).toBe("old");
});
