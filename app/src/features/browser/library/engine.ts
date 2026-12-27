// 搜索引擎：输入的不是网址时用它搜索，只存在这部手机上。
import { prefs } from "../../../store";
import { ENGINE_IDS, type EngineId } from "../address";

export const SEARCH_ENGINE = "ui.browser.search_engine";

export const searchEngine = (): EngineId => prefs.choice(SEARCH_ENGINE, ENGINE_IDS, "bing");
