// 输入页、书签、历史与浏览器设置。标签页与主页面只从这里引用。
export { type AddressInput, addressInput, AddressPanel } from "./AddressPanel";
export { browserEmptied, clearsOnExit, prepareBrowser } from "./clearing";
export { recordVisit, retitleVisit } from "./history";
export { isBookmarked, toggleBookmark } from "./library";
export { type LibraryPart, LibrarySheet } from "./LibrarySheet";
export { BROWSER_SETTINGS_PAGE, registerLibrary } from "./register";
export { StartPage } from "./StartPage";
