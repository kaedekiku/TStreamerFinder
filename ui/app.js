// 配信者さがし - 画面の動き
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
// 画面の中のエラーは、記録(app.log)に残す。記録そのものに失敗したら、開発者向けの表示にだけ出す
const warn = (e) => console.warn(e);
window.addEventListener("error", (e) => invoke("ui_log", { message: `${e.message} (${e.filename}:${e.lineno})` }).catch(warn));
window.addEventListener("unhandledrejection", (e) => invoke("ui_log", { message: `未処理: ${e.reason && (e.reason.stack || e.reason)}` }).catch(warn));

// 見た目(ライト / ダーク)。"system" のときは Windows の設定に合わせる。
// 設定を読む前でも前回の見た目で出せるように、選んだ値を画面側にも覚えておく。
const darkMq = window.matchMedia("(prefers-color-scheme: dark)");
function applyTheme(theme) {
  const t = ["light", "dark"].includes(theme) ? theme : "system";
  document.documentElement.classList.toggle("dark", t === "dark" || (t === "system" && darkMq.matches));
  localStorage.setItem("theme", t);
}
applyTheme(localStorage.getItem("theme"));
darkMq.addEventListener("change", () => applyTheme(localStorage.getItem("theme")));
const PAGE = 60;
let settings = null;
let status = {};
let shown = 0;
let loading = false;
let saveTimer = null;
let browse = null;
let topCatsCache = null;
let lastCatFind = null;
let currentLiveIds = new Set();
// 「♥ 配信中」の帯を押して、♥ の配信者だけを出しているか
let likedOnly = false;

function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") e.className = v;
    else if (k === "text") e.textContent = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v);
  }
  for (const c of kids) if (c != null) e.append(c);
  // 押せる div・span(サムネイル・名前・タグなど)は、キーボードでも選んで押せるようにする
  if (attrs.onclick && !["button", "a", "input", "select", "summary", "label"].includes(tag) && !e.hasAttribute("tabindex")) {
    e.setAttribute("tabindex", "0");
    e.setAttribute("role", "button");
  }
  return e;
}
// role="button" の div・span は、Enter とスペースでも押せる(button 要素と同じ動き)
document.addEventListener("keydown", (ev) => {
  const t = ev.target;
  if ((ev.key === "Enter" || ev.key === " ") && t instanceof HTMLElement && t.getAttribute("role") === "button" && t.tagName !== "BUTTON") {
    ev.preventDefault();
    t.click();
  }
});

// カードの「…」メニュー。カードは overflow:hidden なので、項目をカード内フローで
// 展開すると下端・右端で切れる。項目は position:fixed のポップアップにして、
// ウィンドウ内に収まる座標へクランプする(右端では左へ、下端では上へ開く)。
function menuPosition(anchor, size, viewport) {
  const margin = 8, gap = 4;
  const maxLeft = Math.max(margin, viewport.width - size.width - margin);
  const left = Math.min(Math.max(anchor.right - size.width, margin), maxLeft);
  let top = anchor.bottom + gap;
  if (top + size.height > viewport.height - margin) top = anchor.top - size.height - gap;
  const maxTop = Math.max(margin, viewport.height - size.height - margin);
  top = Math.min(Math.max(top, margin), maxTop);
  return { left, top };
}
function closeMoreMenus(except) {
  for (const m of document.querySelectorAll("details.more-menu[open]")) if (m !== except) m.open = false;
}
function moreMenu(...items) {
  const pop = el("div", { class: "more-menu-pop" }, ...items.filter(Boolean));
  const menu = el("details", { class: "more-menu" }, el("summary", { text: "…", title: "その他の操作" }), pop);
  for (const b of pop.querySelectorAll("button")) b.addEventListener("click", () => { menu.open = false; });
  menu.addEventListener("toggle", () => {
    if (!menu.open) {
      // 開いているあいだに見送った一覧の作り直しを、閉じたあとで行う
      if (reloadAfterMenu) { reloadAfterMenu = false; scheduleReload(); }
      return;
    }
    closeMoreMenus(menu);
    const anchor = menu.querySelector("summary").getBoundingClientRect();
    const pos = menuPosition(anchor, { width: pop.offsetWidth, height: pop.offsetHeight },
      { width: window.innerWidth, height: window.innerHeight });
    pop.style.left = pos.left + "px";
    pop.style.top = pos.top + "px";
  });
  return menu;
}
document.addEventListener("click", (ev) => {
  if (!ev.target.closest("details.more-menu")) closeMoreMenus(null);
});
// Esc では、いちばん手前に開いているものを 1 つだけ閉じる。
// 順は、タグのメニュー →「…」メニュー → 重ねて開いた画面(履歴・ライセンスなど) → カテゴリーの画面 → 設定。
// ブラウザの選択は、その画面の処理が閉じる。入力欄の候補は、入力欄の処理が閉じる。
const ESC_OVERLAYS = [["memoDialog", "memoCancel"], ["history", "hClose"], ["licenses", "licensesClose"], ["raid", "raidClose"], ["cats", "catsClose"]];
document.addEventListener("keydown", (ev) => {
  if (ev.key !== "Escape" || ev.defaultPrevented) return;
  if (browserChoiceResolve) return;
  const shown = (id) => $(id) && !$(id).classList.contains("hidden");
  if (shown("tagmenu")) { $("tagmenu").classList.add("hidden"); return; }
  if (document.querySelector("details.more-menu[open]")) { closeMoreMenus(null); return; }
  for (const [id, closeId] of ESC_OVERLAYS) {
    if (shown(id)) { $(closeId).click(); return; }
  }
  // 設定は「閉じる」と同じく、書きかけの変更を保存してから閉じる
  if (shown("settings")) $("closeSettings").click();
});
// fixed 配置のため、スクロールやウィンドウサイズ変更で位置がずれたら閉じる
document.addEventListener("scroll", (ev) => {
  if (!ev.target.closest || !ev.target.closest(".more-menu-pop")) closeMoreMenus(null);
}, true);
window.addEventListener("resize", () => closeMoreMenus(null));

// 画面の下に短い知らせを出す。action({ label, onClick })を渡すと、ボタン付きで少し長く出す。
function toast(msg, action) {
  const t = $("toast");
  t.replaceChildren(el("span", { text: msg }));
  if (action) {
    t.append(el("button", { text: action.label, onclick: () => { t.classList.add("hidden"); action.onClick(); } }));
  }
  t.classList.remove("hidden");
  clearTimeout(toast.timer);
  // 長い知らせ(失敗の理由など)は、読み終わるまで出しておく
  const ms = action ? 7000 : Math.min(10000, Math.max(2500, msg.length * 100));
  toast.timer = setTimeout(() => t.classList.add("hidden"), ms);
}

// 画面からの命令。失敗したら理由をトーストで知らせて FAILED を返す(呼んだ側は、成功したときの知らせを出さずに戻る)。
// 命令によっては成功しても null を返すので、失敗は null ではなく FAILED で見分ける。
const FAILED = Symbol("failed");
async function safeInvoke(command, args, failLabel) {
  try {
    return await invoke(command, args);
  } catch (e) {
    toast(failLabel ? `${failLabel}: ${e}` : String(e));
    return FAILED;
  }
}

// 配信・ビデオ・クリップを開く前のブラウザ選択。
// 指定ブラウザが未設定なら選択画面を出さず、既定のブラウザでそのまま開く。
let browserChoiceResolve = null;
function closeBrowserChoice(choice) {
  if (!browserChoiceResolve) return;
  const resolve = browserChoiceResolve;
  browserChoiceResolve = null;
  $("browserChoice").classList.add("hidden");
  resolve(choice);
}
function chooseBrowser() {
  const path = settings && typeof settings.browser_path === "string" ? settings.browser_path.trim() : "";
  if (!path) return Promise.resolve("default");
  if (browserChoiceResolve) return Promise.resolve(null);
  $("browserChoicePath").textContent = path;
  $("browserChoice").classList.remove("hidden");
  $("browserChoiceDefault").focus();
  return new Promise((resolve) => { browserChoiceResolve = resolve; });
}
$("browserChoiceDefault").addEventListener("click", () => closeBrowserChoice("default"));
$("browserChoiceCustom").addEventListener("click", () => closeBrowserChoice("custom"));
$("browserChoiceCancel").addEventListener("click", () => closeBrowserChoice(null));
$("browserChoice").addEventListener("click", (ev) => {
  if (ev.target === $("browserChoice")) closeBrowserChoice(null);
});
document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape" && browserChoiceResolve) closeBrowserChoice(null);
});
async function openWithBrowserChoice(command, args) {
  const browserChoice = await chooseBrowser();
  if (!browserChoice) return;
  try {
    await invoke(command, { ...args, browserChoice });
  } catch (e) {
    toast(String(e));
  }
}
const openChannel = (userId, login) => openWithBrowserChoice("open_channel", { userId, login });
const openVideo = (videoId) => openWithBrowserChoice("open_video", { videoId });
const openClip = (url) => openWithBrowserChoice("open_clip", { url });

// 登録した日時と、24 時間以内なら NEW を出す(この機能より前に登録したものは日時不明)
const DAY = 86400;
function addedLabel(ts) {
  if (!ts) return el("span", { class: "when", text: "日時不明(前からの登録)" });
  return el("span", { class: "when", text: new Date(ts * 1000).toLocaleString("ja-JP", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" }) + " に追加" });
}
function newMark(ts) {
  return ts && Date.now() / 1000 - ts < DAY ? el("span", { class: "newmark", text: "NEW", title: "24 時間以内に追加しました" }) : null;
}
// 新しく入れた順(日時不明のものは後ろに、名前順)
function byAddedDesc(a, b) {
  return (b.added_at || 0) - (a.added_at || 0) || a.name.localeCompare(b.name, "ja");
}

function hm(ts) {
  if (!ts) return "-";
  const d = new Date(ts * 1000);
  return d.toLocaleTimeString("ja-JP", { hour: "2-digit", minute: "2-digit" });
}
function rel(ts) {
  if (!ts) return "";
  const m = Math.floor((Date.now() / 1000 - ts) / 60);
  if (m < 1) return "たった今";
  if (m < 60) return `${m}分前`;
  const h = Math.floor(m / 60);
  return h < 24 ? `${h}時間前` : `${Math.floor(h / 24)}日前`;
}
function ymdhm(ts) {
  const d = new Date(ts);
  return d.toLocaleString("ja-JP", { month: "numeric", day: "numeric", weekday: "short", hour: "2-digit", minute: "2-digit" });
}
function uptime(startedAt) {
  const m = Math.max(0, Math.floor((Date.now() - new Date(startedAt).getTime()) / 60000));
  return m < 60 ? `${m}分` : `${Math.floor(m / 60)}時間${m % 60}分`;
}
const LANG = { ja: "日本語", en: "英語", zh: "中国語", "zh-hk": "中国語(香港)", ko: "韓国語" };
const isFollowedGame = (id) => !!settings && settings.followed_games.some((g) => g.id === id);
const isFollowedTag = (t) => !!settings && settings.followed_tags.some((x) => x.toLowerCase() === t.toLowerCase());
const isExcludedGame = (id) => !!settings && settings.excluded_games.some((g) => g.id === id);

// サムネイル画像。読み込みに失敗したら少し待って取り直す。
// Twitch のプレビューが未生成のときは「404_preview」画像へ転送されて表示されるため、
// その場合も少し待って取り直す(配信開始直後や、ビデオの処理中によくある)。
function thumbImg(src) {
  const img = el("img", { loading: "lazy", alt: "" });
  if (!src) return img;
  let tries = 0;
  const bust = (u) => u + (u.includes("?") ? "&" : "?") + "r=" + Date.now();
  img.addEventListener("error", () => {
    if (tries < 2) {
      tries++;
      setTimeout(() => { if (img.isConnected) img.src = bust(src); }, 1500 * tries);
    } else {
      img.remove();
    }
  });
  img.addEventListener("load", () => {
    if ((img.currentSrc || "").includes("404_preview") && tries < 3) {
      tries++;
      setTimeout(() => { if (img.isConnected) img.src = bust(src); }, 30000);
    }
  });
  img.src = src;
  return img;
}

// ---------------- タブ(ライブ / ビデオ / チャンネル) ----------------
// タブを切り替えても各画面の検索条件と結果はそのまま残る(表示・非表示だけを切り替える)。
// ライブの自動更新・通知はバックエンドで動くため、どのタブでも止まらない。
let currentTab = "live";
function switchTab(name) {
  currentTab = name;
  for (const b of document.querySelectorAll("#tabs .tab")) {
    const on = b.dataset.tab === name;
    b.classList.toggle("on", on);
    b.setAttribute("aria-selected", on ? "true" : "false");
  }
  $("tabLive").classList.toggle("hidden", name !== "live");
  $("tabVideo").classList.toggle("hidden", name !== "video");
  $("tabChannel").classList.toggle("hidden", name !== "channel");
  // 並べ方・絞り込み・件数はライブ一覧のものなので、ライブタブのときだけ出す
  for (const id of ["sort", "q", "count"]) $(id).classList.toggle("hidden", name !== "live");
}
for (const b of document.querySelectorAll("#tabs .tab")) {
  b.addEventListener("click", () => switchTab(b.dataset.tab));
}

// ---------------- ビデオ・チャンネル検索 ----------------

let vodCursor = null;
let vodArgs = null;
let vodLoading = false;
let chanLoading = false;

function showVod(title, note) {
  $("vodResults").classList.remove("hidden");
  $("vodHint").classList.add("hidden");
  $("vodTitle").textContent = title;
  $("vodNote").textContent = note || "";
  $("vodEmpty").classList.add("hidden");
}
function showChan(title, note) {
  $("chanResults").classList.remove("hidden");
  $("chanHint").classList.add("hidden");
  $("chanTitle").textContent = title;
  $("chanNote").textContent = note || "";
  $("chanEmpty").classList.add("hidden");
}

function videoCard(v) {
  const open = () => openVideo(v.id);
  const badges = el("div", { class: "badges" });
  const typeLabel = { archive: "アーカイブ", highlight: "ハイライト", upload: "アップロード" }[v.video_type];
  if (typeLabel) badges.append(el("span", { class: "badge cat", text: typeLabel }));
  if (v.language && v.language !== "ja") badges.append(el("span", { class: "badge lang", text: LANG[v.language] || v.language }));
  const img = thumbImg(v.thumbnail);
  const thumb = el("div", { class: "thumb", title: "Twitch でビデオを開く", onclick: open },
    img,
    badges,
    el("span", { class: "viewers plain", text: `再生 ${v.view_count.toLocaleString()}` }),
    v.duration ? el("span", { class: "uptime", text: v.duration }) : null);
  const when = v.published_at
    ? new Date(v.published_at).toLocaleString("ja-JP", { year: "numeric", month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" })
    : "";
  const ngB = el("button", {
    text: "✕ チャンネルを非表示",
    title: "このチャンネルを今後一覧に出しません(設定から戻せます)",
    onclick: async () => {
      if (!await setMark({ user_id: v.user_id, user_login: v.user_login, user_name: v.user_name, game_id: v.game_id, game_name: v.game_name, tags: null }, -1)) return;
      for (const c of [...$("vodGrid").children]) if (c.dataset.userId === v.user_id) c.remove();
    },
  });
  const exB = v.game_id
    ? el("button", {
        text: "カテゴリーを除外",
        title: `カテゴリー「${v.game_name}」を今後一覧に出しません(設定から戻せます)`,
        onclick: async () => {
          if (!await excludeGame(v.game_id, v.game_name)) return;
          for (const c of [...$("vodGrid").children]) if (c.dataset.gameId === v.game_id) c.remove();
        },
      })
    : null;
  const cardEl = el("div", { class: "card" },
    thumb,
    el("div", { class: "body" },
      el("div", { class: "name", title: `${v.user_name} を Twitch で開く`, onclick: () => openChannel(v.user_id, v.user_login) },
        v.user_name + " ",
        v.user_login.toLowerCase() !== v.user_name.toLowerCase() ? el("span", { class: "login", text: v.user_login }) : null),
      el("div", { class: "game" }, el("span", { class: "gname", text: v.game_name || "カテゴリーなし", title: v.game_name || "" })),
      el("div", { class: "title", text: v.title, title: v.title }),
      el("div", { class: "meta", text: when ? `${when} 公開` : "" }),
      el("div", { class: "actions" },
        el("div", { class: "actions-row" },
          ngB, moreMenu(el("button", {text:"あとで見る", onclick:()=>bookmark({kind:"video",id:v.id,title:v.title,name:v.user_name,thumbnail:v.thumbnail,url:v.url})}), exB)))));
  cardEl.dataset.userId = v.user_id;
  cardEl.dataset.gameId = v.game_id || "";
  return cardEl;
}

function clipCard(c) {
  const open = () => openClip(c.url);
  const card = el("div", {class:"card"}, el("div",{class:"thumb",onclick:open},thumbImg(c.thumbnail_url),el("span",{class:"viewers plain",text:`再生 ${Number(c.view_count||0).toLocaleString()}`}),el("span",{class:"uptime",text:c.duration||""})),el("div",{class:"body"},el("div",{class:"name",text:c.broadcaster_name||c.creator_name}),el("div",{class:"title",text:c.title,title:c.title}),el("div",{class:"meta",text:c.created_at?new Date(c.created_at).toLocaleDateString("ja-JP"):""}),el("div",{class:"actions"},el("div",{class:"actions-row"},moreMenu(el("button",{text:"あとで見る",onclick:()=>bookmark({kind:"video",id:c.id,title:c.title,name:c.broadcaster_name,thumbnail:c.thumbnail_url,url:c.url})}))))));
  return card;
}

// ビデオ検索の「好きなカテゴリーで」の選択肢を、設定のフォロー中カテゴリーに合わせる
function renderVodFavOptions() {
  const sel = $("vodFav");
  const games = settings ? settings.followed_games : [];
  const keep = sel.value;
  sel.replaceChildren();
  if (!games.length) {
    sel.append(el("option", { value: "", text: "好きなカテゴリーがまだありません(カテゴリー検索で「☆ フォロー」)" }));
    sel.disabled = true;
    return;
  }
  sel.disabled = false;
  sel.append(el("option", { value: "__all__", text: `好きなカテゴリーすべて(${games.length}件)` }));
  for (const g of games) sel.append(el("option", { value: g.id, text: g.name }));
  if (keep === "__all__" || games.some((g) => g.id === keep)) sel.value = keep;
}

function syncVodMode() {
  const fav = $("vodMode").value === "favorite";
  $("vodQuery").classList.toggle("hidden", fav);
  $("vodFav").classList.toggle("hidden", !fav);
  if (fav) renderVodFavOptions();
}

async function searchVideos(more) {
  if (vodLoading) return;
  vodLoading = true;
  try {
    let args;
    if (more && vodArgs) {
      args = { ...vodArgs, after: vodCursor };
    } else if ($("vodMode").value === "favorite") {
      // 好きなカテゴリーは ID が分かっているので、名前解決を省いてそのまま渡す
      const sel = $("vodFav");
      if (sel.value === "__all__") {
        if (!settings || !settings.followed_games.length) { toast("好きなカテゴリーがまだありません。カテゴリー検索で「☆ フォロー」を押すと入ります"); return; }
        args = {
          mode: "favorite_all",
          query: "",
          language: $("vodLang").value || null,
          videoType: $("vodType").value,
          period: $("vodPeriod").value,
          sort: $("vodSort").value,
          after: null,
          resolvedId: "__favorite_all__",
          sourceLabel: null,
        };
      } else {
        const game = settings && settings.followed_games.find((g) => g.id === sel.value);
        if (!game) { toast("好きなカテゴリーがまだありません。カテゴリー検索で「☆ フォロー」を押すと入ります"); return; }
        args = {
          mode: "category",
          query: game.name,
          language: $("vodLang").value || null,
          videoType: $("vodType").value,
          period: $("vodPeriod").value,
          sort: $("vodSort").value,
          after: null,
          resolvedId: game.id,
          sourceLabel: `カテゴリー「${game.name}」のビデオ`,
        };
      }
    } else {
      args = {
        mode: $("vodMode").value,
        query: $("vodQuery").value.trim(),
        language: $("vodLang").value || null,
        videoType: $("vodType").value,
        period: $("vodPeriod").value,
        sort: $("vodSort").value,
        after: null,
        resolvedId: null,
        sourceLabel: null,
      };
      if (!args.query) { toast("探す言葉を入力してください"); return; }
    }
    if ($("clipMode").checked) {
      let clipMode = args.mode, clipQuery = args.query || "", resolved = args.resolvedId;
      if (args.mode === "favorite_all") { clipMode = "favorite_all"; clipQuery = settings.followed_games.map(g=>g.id).join(","); }
      if (args.mode === "category") clipMode = "category";
      const clipPage = await invoke("search_clips", {mode:clipMode, query:clipQuery, period:args.period, after:more?vodCursor:null, resolvedId:resolved});
      const grid = $("vodGrid"); if (!more) grid.replaceChildren();
      for (const c of clipPage.data || []) grid.append(clipCard(c));
      vodCursor = clipPage.pagination?.cursor || null; vodArgs = args;
      showVod("クリップ検索", "カテゴリーまたはチャンネルのクリップ");
      $("vodMore").classList.toggle("hidden", !vodCursor);
      if (!grid.children.length) { $("vodEmpty").textContent = "クリップが見つかりませんでした。"; $("vodEmpty").classList.remove("hidden"); }
      return;
    }
    const page = args.mode === "favorite_all"
      ? await invoke("search_videos_favorite_all", {
          language: args.language, videoType: args.videoType,
          period: args.period, sort: args.sort, after: args.after,
        })
      : await invoke("search_videos", args);
    vodArgs = { ...args, resolvedId: page.resolved_id, sourceLabel: page.source_label };
    vodCursor = page.cursor;
    showVod(page.source_label, page.note || "");
    const grid = $("vodGrid");
    if (!more) grid.replaceChildren();
    for (const v of page.items) grid.append(videoCard(v));
    $("vodMore").classList.toggle("hidden", !vodCursor);
    if (grid.children.length === 0) {
      $("vodEmpty").textContent = "条件に合うビデオは見つかりませんでした。言語や期間を変えてみてください。";
      $("vodEmpty").classList.remove("hidden");
    }
  } catch (e) {
    toast(String(e));
  } finally {
    vodLoading = false;
  }
}

// Twitch の公式 API ではフォロー/解除ができない(2021年に廃止)ため、
// ボタンは Twitch のチャンネルページを開く。フォロー中かどうかは読み取りで分かる。
function followButton(c, open) {
  if (status.no_login) {
    return el("button", {
      text: "Twitch でフォロー",
      title: "ログインなしで使っているため、フォロー中かどうかは分かりません。押すと Twitch のチャンネルページが開きます",
      onclick: () => { toast("Twitch のページでフォローボタンを押してください"); open(); },
    });
  }
  if (!status.logged_in) {
    return el("button", {
      text: "Twitch でフォロー",
      title: "ログインしていないため、フォロー中かどうかは分かりません。押すと Twitch のチャンネルページが開きます",
      onclick: () => { toast("Twitch のページでフォローボタンを押してください"); open(); },
    });
  }
  if (c.followed_known && c.followed) {
    return el("button", {
      class: "onb", text: "フォロー中",
      title: "Twitch でフォロー中です。解除は Twitch のチャンネルページでできます(押すと開きます)",
      onclick: () => { toast("解除は Twitch のページでできます。終わったら「フォロー状態を更新」を押してください"); open(); },
    });
  }
  return el("button", {
    text: "Twitch でフォロー",
    title: "Twitch の公式 API ではフォローできないため、チャンネルページを開きます。ページのフォローボタンを押してください",
    onclick: () => { toast("Twitch のページでフォローボタンを押してください。終わったら「フォロー状態を更新」を押すと表示に反映されます"); open(); },
  });
}

function channelCard(c) {
  const open = () => openChannel(c.user_id, c.login);
  const badges = el("div", { class: "badges" });
  badges.append(el("span", { class: "badge " + (c.is_live ? "new" : "lang"), text: c.is_live ? "配信中" : "オフライン" }));
  if (c.liked) badges.append(el("span", { class: "badge like", text: "♥" }));
  if (c.followed_known && c.followed) badges.append(el("span", { class: "badge", text: "フォロー中" }));
  if (c.language && c.language !== "ja") badges.append(el("span", { class: "badge lang", text: LANG[c.language] || c.language }));
  const img = thumbImg(c.thumbnail);
  const thumb = el("div", { class: "thumb", title: "Twitch で開く", onclick: open }, img, badges);
  const tags = el("div", { class: "tags", title: c.tags.join(" · ") });
  for (const t of c.tags) {
    tags.append(el("span", {
      class: "tag" + (isFollowedTag(t) ? " followed" : ""), text: t,
      title: `タグ「${t}」でチャンネルを探す`,
      onclick: () => { $("chanQuery").value = ""; $("chanTag").value = t; searchChannels(); },
    }));
  }
  const metaBits = [];
  if (c.last_seen) metaBits.push(`最後に見かけた: ${rel(c.last_seen)}`);
  if (c.sessions > 1) metaBits.push(`これまで ${c.sessions} 回見かけた`);
  return el("div", { class: "card" },
    thumb,
    el("div", { class: "body" },
      el("div", { class: "name", title: `${c.name} を Twitch で開く`, onclick: open },
        c.name + " ",
        c.login.toLowerCase() !== c.name.toLowerCase() ? el("span", { class: "login", text: c.login }) : null),
      el("div", { class: "game" }, el("span", { class: "gname", text: c.game_name || "カテゴリーなし", title: c.game_name || "" })),
      el("div", { class: "title", text: c.title, title: c.title }),
      tags,
      el("div", { class: "meta", text: metaBits.join(" · "), title: metaBits.join(" · ") }),
      el("div", { class: "actions" },
        el("div", { class: "actions-row" },
          el("button", {
            class: "likeb" + (c.liked ? " on" : ""), text: c.liked ? "♥ 好き" : "♡ 好き",
            title: "好きな配信者にする(一覧の上のほうに出て、配信開始を通知します)",
            onclick: async (ev) => {
              const btn = ev.currentTarget;
              await setMark({ user_id: c.user_id, user_login: c.login, user_name: c.name, game_id: null, game_name: null, tags: c.tags }, c.liked ? 0 : 1);
              c.liked = !c.liked;
              btn.textContent = c.liked ? "♥ 好き" : "♡ 好き";
              btn.classList.toggle("on", c.liked);
            },
          }), el("button", {text:"✕ チャンネルを非表示", title:"このチャンネルを今後一覧に出しません(設定から戻せます)", onclick:()=>setMark({user_id:c.user_id,user_login:c.login,user_name:c.name,game_id:null,game_name:null,tags:c.tags},-1)}),
          moreMenu(followButton(c,open), el("button", {text:"あとで見る", onclick:()=>bookmark({kind:"channel",id:c.user_id,login:c.login,name:c.name,thumbnail:c.thumbnail})}), el("button", { text: "チャンネルを開く", onclick: open }), el("button", {
            text: "この人のビデオ",
            onclick: () => {
              $("vodMode").value = "channel";
              syncVodMode();
              $("vodQuery").value = c.login;
              switchTab("video");
              searchVideos(false);
            },
          }))))));
}

async function searchChannels() {
  if (chanLoading) return;
  const query = $("chanQuery").value.trim();
  const tag = $("chanTag").value.trim();
  if (!query && !tag) { toast("名前かタグのどちらかを入力してください"); return; }
  chanLoading = true;
  try {
    const page = await invoke("search_channels_offline", {
      query,
      tag,
      language: $("chanLang").value || null,
    });
    showChan(
      query ? `「${query}」のチャンネル` : `タグ「${tag}」のチャンネル`,
      page.note);
    const grid = $("chanGrid");
    grid.replaceChildren();
    for (const c of page.items) grid.append(channelCard(c));
    if (page.items.length === 0) {
      $("chanEmpty").textContent = "条件に合うチャンネルは見つかりませんでした。";
      $("chanEmpty").classList.remove("hidden");
    }
  } catch (e) {
    toast(String(e));
  } finally {
    chanLoading = false;
  }
}

$("vodSearch").addEventListener("click", () => searchVideos(false));
$("vodQuery").addEventListener("keydown", (e) => { if (e.key === "Enter") searchVideos(false); });
$("vodMode").addEventListener("change", syncVodMode);
$("vodFav").addEventListener("change", () => searchVideos(false));
$("chanSearch").addEventListener("click", searchChannels);
$("chanFollowRefresh").addEventListener("click", async () => {
  try {
    const n = await invoke("refresh_followed");
    toast(`フォロー中のチャンネル(${n}件)を取り直しました`);
    if (!$("chanResults").classList.contains("hidden")) searchChannels();
  } catch (e) {
    toast(String(e));
  }
});
for (const id of ["chanQuery", "chanTag"]) {
  $(id).addEventListener("keydown", (e) => { if (e.key === "Enter") searchChannels(); });
}
$("vodMore").addEventListener("click", () => searchVideos(true));
$("vodClose").addEventListener("click", () => {
  $("vodResults").classList.add("hidden");
  $("vodHint").classList.remove("hidden");
  $("vodGrid").replaceChildren();
  vodCursor = null;
  vodArgs = null;
});
$("chanClose").addEventListener("click", () => {
  $("chanResults").classList.add("hidden");
  $("chanHint").classList.remove("hidden");
  $("chanGrid").replaceChildren();
});

// ---------------- 状態表示 ----------------

// 配信の一覧を取れる状態か。ログインしているか、ログインなしで使っている(client_secret.txt がある)か
const canFetch = (s) => !!(s.logged_in || s.no_login);

function renderStatus() {
  const s = status;
  const st = $("status");
  // 自分が配信中のあいだは、レイド先のボタンを目立たせる
  const rb = $("openRaid");
  rb.classList.toggle("live-on", !!s.self_live);
  rb.title = s.self_live
    ? "配信中です。終えるときのレイド先の候補を出します"
    : "配信を終えるときのレイド先の候補を出します(規模の近い日本語の配信を、レイドしやすい順に並べます)";
  const autoOn = !!settings && settings.auto_scan;
  st.classList.toggle("err", !!s.last_error);
  if (!s.has_client_id) st.textContent = "Client ID が未設定です";
  else if (!canFetch(s)) st.textContent = s.last_error || "ログインしていません";
  else if (s.scanning && !s.last_scan_at && s.cache_at) {
    // 起動直後: 前回の結果(キャッシュ)を表示しながら、裏で取り直している
    st.textContent = `前回の結果を表示中(最終取得 ${hm(s.cache_at)}・${rel(s.cache_at)})/ 取得中… ${s.pages} ページ・候補 ${s.kept} 件`;
  }
  else if (s.scanning) {
    st.textContent = `取得中… ${s.pages} ページ目 / 候補 ${s.kept} 件` + (s.last_scan_at ? `(表示は ${hm(s.last_scan_at)}・${rel(s.last_scan_at)} の結果)` : "");
  }
  else if (s.last_error) st.textContent = s.last_error;
  else if (s.last_scan_at) {
    st.textContent = `最終更新 ${hm(s.last_scan_at)}(${rel(s.last_scan_at)}・${s.pages} ページ・${s.last_scan_secs} 秒)/ ` + (autoOn ? `次 ${hm(s.next_scan_at)}` : "自動更新はオフ");
  }
  else if (s.cache_at) st.textContent = `前回の結果を表示中(最終取得 ${hm(s.cache_at)}・${rel(s.cache_at)})` + (autoOn ? "" : " / 自動更新はオフ");
  else st.textContent = autoOn ? "まもなく取得します" : "自動更新はオフ(「更新」を押すと取得します)";
  // 自動更新がオフのあいだに条件を変えたとき。長くなるとボタンが次の行へ送られるので、付け足さずに置き換える
  if (s.has_client_id && canFetch(s) && s.needs_refresh && !s.scanning && !s.last_error) {
    const at = s.last_scan_at || s.cache_at;
    st.textContent = "条件を変えました。「更新」で取り直します" + (at ? `(表示は ${hm(at)} の結果)` : "");
  }
  if (s.logged_in && s.quiet_now) st.textContent += " / 自分の配信中のため通知を止めています";
  $("refresh").disabled = !!s.scanning || !canFetch(s);

  // はじめの準備
  const needSetup = !s.has_client_id || !canFetch(s);
  $("setup").classList.toggle("hidden", !needSetup);
  $("setupNoCid").classList.toggle("hidden", !!s.has_client_id);
  $("setupLogin").classList.toggle("hidden", !s.has_client_id || canFetch(s));
  $("dataDir").textContent = s.data_dir || "";
  renderAccount();
}

function renderSummary() {
  if (!settings) return;
  const s = settings;
  const parts = [];
  if (s.fav_only && s.followed_games.length) parts.push(`好きなカテゴリー ${s.followed_games.length} 件から`);
  else if (s.fav_only) parts.push("好きなカテゴリーで検索(まだ無いので全体から)");
  else parts.push("選んだ言語の配信全体から");
  parts.push(`言語: ${s.languages.map((l) => LANG[l] || l).join("・")}`);
  parts.push(`視聴者 ${s.min_viewers}〜${s.max_viewers} 人`);
  if (s.excluded_games.length) parts.push(`除外カテゴリー ${s.excluded_games.length} 件`);
  if (s.include_tags.length) parts.push(`タグ: ${s.include_tags.join("・")} のどれか`);
  if (s.exclude_tags.length) parts.push(`除外タグ ${s.exclude_tags.length} 件`);
  if (status.no_login) parts.push("ログインなし");
  else if (s.hide_followed) parts.push(`フォロー中(${status.followed_count ?? 0})は出さない`);
  if ((!s.fav_only && s.followed_games.length) || s.followed_tags.length) parts.push(`フォロー中: カテゴリー ${s.followed_games.length} 件・タグ ${s.followed_tags.length} 件`);
  $("summary").textContent = parts.join("  ·  ");
  renderConditionChips();
  // 「好きなカテゴリーで検索」の切り替えと、フォロー中のカテゴリーが無いときの注意を実状態に合わせる
  $("favOnly").checked = !!s.fav_only;
  $("autoScan").checked = !!s.auto_scan;
  $("favOnlyWarn").classList.toggle("hidden", !(s.fav_only && s.followed_games.length === 0));
  renderVodFavOptions();
}

function renderConditionChips() {
  if (!settings) return;
  const s = settings, box = $("conditionChips"), chips = [];
  const add = (label, clear) => chips.push(chip(label, () => { clear(); saveNow(); }));
  if (s.languages.length) add(`言語 ${s.languages.map(l => LANG[l] || l).join("・")}`, () => { s.languages = []; });
  add(`視聴者 ${s.min_viewers}〜${s.max_viewers}`, () => { s.min_viewers = 0; s.max_viewers = 999999; });
  if (s.fav_only) add("好きなカテゴリーのみ", () => { s.fav_only = false; $("favOnly").checked = false; });
  if (s.include_tags.length) add(`含むタグ: ${s.include_tags.join("・")}`, () => { s.include_tags = []; });
  if (s.exclude_tags.length) add(`除外タグ: ${s.exclude_tags.join("・")}`, () => { s.exclude_tags = []; });
  if (browse) add(browse.game ? `カテゴリー: ${browse.game.name}` : `タグ: ${browse.tag}`, () => { setBrowse(null); });
  box.replaceChildren(...chips);
  $("conditionBody").classList.toggle("hidden", !s.search_open);
  $("conditionToggle").textContent = s.search_open ? "条件を閉じる" : "条件";
  for (const b of $("density").querySelectorAll("button")) b.classList.toggle("on", b.dataset.density === (s.card_density || "standard"));
  document.body.dataset.density = s.card_density || "standard";
  renderPresets();
}
function renderPresets() {
  const sel = $("presetSelect"); if (!sel) return;
  const keep = sel.value; sel.replaceChildren(el("option", { value: "", text: "選んで適用" }));
  (settings.presets || []).forEach((p, i) => sel.append(el("option", { value: String(i), text: p.name })));
  if (keep && Number(keep) < (settings.presets || []).length) sel.value = keep;
}

// ---------------- 一覧 ----------------

// 一覧に出せる件数の上限。取ってきた一覧(page.max_shown)の値に合わせる
let maxShown = 1000;
// 作り直しの途中に、もう一度作り直す必要が出たか(終わったあとに作り直す)
let reloadPending = false;

async function loadStreams(reset) {
  if (loading) {
    // 前は捨てていたので、取得の途中経過や並べ方の変更が、次の作り直しまで反映されなかった
    if (reset) reloadPending = true;
    return;
  }
  // 作り直すときは、今出ている件数まで取る(前は 200 件で切れ、作り直すたびに後ろが消えた)
  const want = reset ? Math.min(Math.max(shown, PAGE), maxShown) : Math.min(PAGE, maxShown - shown);
  if (want <= 0) return;
  loading = true;
  try {
    const offset = reset ? 0 : shown;
    const query = $("q").value.trim();
    const page = await invoke("get_streams", { sort: $("sort").value, offset, limit: want, query: query || null, likedOnly });
    // 続きを読んだときは、前に読んだ分に足す(あとで見るの「配信中」の判定に使う)
    if (reset) currentLiveIds = new Set();
    for (const x of page.items) currentLiveIds.add(x.user_id);
    for (const x of page.liked_live) currentLiveIds.add(x.user_id);
    const note = $("sortNote");
    note.classList.toggle("hidden", !page.no_liked);
    note.textContent = page.no_liked ? "♥ を付けた配信者がまだいないため、「♥ と似ている順」は視聴者が多い順と同じになっています。気に入った配信者に ♡ 好き を押すと、似ている配信者が上に来ます。" : "";
    const grid = $("grid");
    if (reset) {
      const y = document.querySelector("main").scrollTop;
      grid.replaceChildren();
      shown = 0;
      requestAnimationFrame(() => (document.querySelector("main").scrollTop = y));
    }
    for (const it of page.items) grid.append(card(it));
    // ♥ 配信中の帯は、ページに分ける前の全体から作る(続きを読んでも数が変わらないように)
    const liveLikes = page.liked_live;
    if (reset) await refreshLikedNext();
    renderFavoriteBand(liveLikes);
    // ♥ の配信が無くなったら、♥ だけの表示も外す(外す手段が無いまま空の一覧が残らないように)
    if (likedOnly && !liveLikes.length) { likedOnly = false; fb.classList.remove("selected"); setTimeout(() => { shown = 0; loadStreams(true); }, 0); }
    shown += page.items.length;
    if (page.max_shown) maxShown = page.max_shown;
    const capped = page.total > maxShown && shown >= maxShown;
    $("count").textContent = capped ? `${page.total} 件(先頭の ${maxShown} 件を表示)` : `${page.total} 件`;
    $("more").classList.toggle("hidden", shown >= page.total || shown >= maxShown);
    const empty = $("empty");
    if (page.total === 0) {
      empty.classList.remove("hidden");
      if (!canFetch(status)) empty.textContent = "";
      else if (query) empty.textContent = `「${query}」を名前・タイトルに含む配信は、今の一覧にありません。`;
      else if (!status.scanning && !status.last_scan_at && !(settings && settings.auto_scan)) empty.textContent = "自動更新はオフです。上の「⟳ 更新」を押すと、配信中の一覧を取得します。";
      else if (status.scanning || !status.last_scan_at) empty.textContent = "配信中の一覧を取得しています…";
      else { empty.textContent = "条件に合う配信は今ありません。条件を緩めてみてください。"; const relax=document.createElement("div"); relax.className="relax"; const mk=(label,fn)=>{const b=document.createElement("button");b.textContent=label;b.addEventListener("click",fn);relax.appendChild(b);}; mk("視聴者数を広げる",()=>{settings.max_viewers=Math.max(settings.max_viewers*2,20);saveNow();}); if(settings.fav_only) mk("好きなカテゴリーのみを外す",()=>{settings.fav_only=false;$("favOnly").checked=false;saveNow();}); if(settings.exclude_tags.length) mk("除外タグを外す",()=>{settings.exclude_tags=[];saveNow();}); if(settings.include_tags.length) mk("含むタグを外す",()=>{settings.include_tags=[];saveNow();}); empty.appendChild(relax); }
    } else empty.classList.add("hidden");
  } catch (e) {
    toast(String(e));
  } finally {
    loading = false;
    if (reloadPending) {
      reloadPending = false;
      scheduleReload(0);
    }
  }
}

// ♥ の配信者が次に配信しそうな時(liked_next)。数分ごとか、♥ を付け外ししたときだけ読み直す
let likedNext = [];
let likedNextAt = 0;
async function refreshLikedNext(force) {
  if (!force && Date.now() - likedNextAt < 5 * 60 * 1000) return;
  try {
    likedNext = await invoke("liked_next");
    likedNextAt = Date.now();
  } catch (_) {
    // 読めなくても一覧は出す(帯の「次はいつ頃」が出ないだけ)
  }
}

// 「次はいつ頃」の短い表示(今日 21時台 / 明日 9時台 / 水曜 20時台)
const WEEKDAYS = ["月", "火", "水", "木", "金", "土", "日"];
function nextLabel(n) {
  const at = new Date(n.at * 1000);
  const today = new Date(); today.setHours(0, 0, 0, 0);
  const day = new Date(at); day.setHours(0, 0, 0, 0);
  const days = Math.round((day - today) / 86400000);
  const d = days <= 0 ? "今日" : days === 1 ? "明日" : `${WEEKDAYS[n.weekday]}曜`;
  return `${d} ${n.hour}時台`;
}
function nextTitle(n) {
  return `記録のある配信 ${n.total} 回のうち ${n.hits} 回が、${WEEKDAYS[n.weekday]}曜の ${n.hour}時台に始まっています(目安です)`;
}

// ♥ 配信中の帯: 配信中の ♥ を名前で並べ(押すと開く)、配信していない ♥ の「次はいつ頃」を近い順に添える
function renderFavoriteBand(liveLikes) {
  const fb = $("favoriteLive");
  const liveIds = new Set(liveLikes.map(x => x.user_id));
  const upcoming = likedNext.filter(n => !liveIds.has(n.user_id)).slice(0, 8);
  fb.classList.toggle("hidden", !liveLikes.length && !upcoming.length);
  fb.classList.toggle("selected", likedOnly);
  const kids = [];
  if (liveLikes.length) {
    kids.push(el("button", { class: "fav-toggle", text: `♥ 配信中 ${liveLikes.length}人`, "aria-pressed": String(likedOnly), title: likedOnly ? "押すと、ほかの配信も出します" : "押すと、♥ の配信者だけを出します", onclick: () => { likedOnly = !likedOnly; shown = 0; loadStreams(true); } }));
    const live = el("span", { class: "fav-live" });
    for (const x of liveLikes) {
      live.append(el("span", { class: "fav-chip", title: `${x.user_name} を Twitch で開く${x.game_name ? `(${x.game_name})` : ""}`, onclick: () => openChannel(x.user_id, x.user_login) },
        x.user_name, el("span", { class: "fav-sub", text: ` ${x.viewer_count}人 · ${uptime(x.started_at)}` })));
    }
    kids.push(live);
  }
  if (upcoming.length) {
    const next = el("span", { class: "fav-next" }, el("span", { class: "fav-next-head", text: "次はいつ頃:" }));
    for (const n of upcoming) next.append(el("span", { class: "fav-next-item", title: nextTitle(n), text: `${n.name} ${nextLabel(n)}` }));
    kids.push(next);
  }
  fb.replaceChildren(...kids);
}

// 取得の途中経過などで一覧を作り直す。続けて届いたものはまとめて、多くても 3 秒に 1 回にする。
// 「…」メニューが開いているあいだは作り直さず、閉じてから作り直す(押そうとした項目が消えないように)。
let reloadTimer = null;
let reloadFirstAt = 0;
let reloadAfterMenu = false;
function scheduleReload(delay = 300) {
  const now = Date.now();
  if (!reloadFirstAt) reloadFirstAt = now;
  const wait = Math.max(0, Math.min(delay, reloadFirstAt + 3000 - now));
  clearTimeout(reloadTimer);
  reloadTimer = setTimeout(() => {
    reloadFirstAt = 0;
    if ($("grid").querySelector("details.more-menu[open]")) { reloadAfterMenu = true; return; }
    loadStreams(true);
  }, wait);
}

// 1 分ごとに、作り直さずに配信時間の文字だけを差し替える
function refreshTimes() {
  for (const u of $("grid").querySelectorAll(".uptime[data-started]")) u.textContent = uptime(u.dataset.started);
}

function card(it) {
  const badges = el("div", { class: "badges" });
  if (it.liked) badges.append(el("span", { class: "badge like", text: "♥" }));
  if (it.fav_category) badges.append(el("span", { class: "badge cat", text: "★カテゴリー", title: "フォロー中のカテゴリー・タグの配信" }));
  if (it.is_new) badges.append(el("span", { class: "badge new", text: "NEW", title: "最近初めて見つかった配信者" }));
  if (it.followed) badges.append(el("span", { class: "badge", text: "フォロー中" }));
  if (it.language && it.language !== "ja") badges.append(el("span", { class: "badge lang", text: LANG[it.language] || it.language }));

  const open = () => openChannel(it.user_id, it.user_login);
  const img = thumbImg(it.thumbnail);
  const thumb = el("div", { class: "thumb", title: "Twitch で開く", onclick: open },
    img,
    badges,
    el("span", { class: "viewers", text: `${it.viewer_count} 人` }),
    el("span", { class: "uptime", "data-started": it.started_at, text: uptime(it.started_at) }));

  // カードの高さをそろえるため、タグは2段までしか見せない。入りきらない分も読めるよう、全部を title に入れる
  const tags = el("div", { class: "tags", title: it.tags.join(" · ") });
  for (const t of it.tags) {
    tags.append(el("span", { class: "tag" + (isFollowedTag(t) ? " followed" : ""), text: t, onclick: (ev) => tagMenu(ev, t) }));
  }
  const metaBits = [];
  if (it.memo) metaBits.push(`メモ: ${it.memo}`);
  if (it.usual_slot) metaBits.push(`よく配信: ${it.usual_slot}`);
  if (it.seen_sessions > 1) metaBits.push(`これまで ${it.seen_sessions} 回見かけた`);
  if (it.opened_count > 0) metaBits.push(`${it.opened_count} 回開いた`);

  const likeB = el("button", {
    class: "likeb" + (it.liked ? " on" : ""), text: it.liked ? "♥ 好き" : "♡ 好き",
    title: "好きな配信者にする(一覧の上のほうに出て、配信開始を通知します)",
    onclick: () => setMark(it, it.liked ? 0 : 1),
  });
  const ngB = el("button", { text: "✕ チャンネルを非表示", title: "このチャンネルを今後一覧に出しません(設定から戻せます)", onclick: () => setMark(it, -1) });
  const exB = it.game_id
    ? el("button", { text: "カテゴリーを除外", title: `カテゴリー「${it.game_name}」の配信を今後一覧に出しません(設定から戻せます)`, onclick: () => excludeGame(it.game_id, it.game_name) })
    : null;
  const hB = el("button", { text: "履歴", onclick: () => openHistory(it.user_id) });
  const memoB = el("button", { text: it.memo ? "メモを直す" : "メモ", onclick: () => editMemo({ user_id: it.user_id, login: it.user_login, name: it.user_name, memo: it.memo }) });

  return el("div", { class: "card" + (it.liked ? " liked" : "") },
    thumb,
    el("div", { class: "body" },
      el("div", { class: "name", title: `${it.user_name} を Twitch で開く`, onclick: open }, it.user_name + " ",
        it.user_login.toLowerCase() !== it.user_name.toLowerCase() ? el("span", { class: "login", text: it.user_login }) : null),
      el("div", { class: "game" },
        el("span", { class: "gname", text: it.game_name || "カテゴリーなし", title: it.game_name || "" }),
        it.game_id ? el("button", {
          class: "catb" + (isFollowedGame(it.game_id) ? " on" : ""),
          text: isFollowedGame(it.game_id) ? "★" : "☆",
          title: isFollowedGame(it.game_id) ? `「${it.game_name}」のフォローを外す` : `「${it.game_name}」をフォローする`,
          onclick: () => toggleFollowGame({ id: it.game_id, name: it.game_name }),
        }) : null),
      el("div", { class: "title", text: it.title, title: it.title }),
      tags,
      // どのカードも同じ高さにする(続けて非表示にするとき、ボタンが同じ位置に来るように)。
      // 中身が無い行も場所だけ取る。「♥ と似ている」の行は、その並べ方のときだけ取る。
      ($("sort").value === "similar" || $("sort").value === "foryou") ? el("div", { class: "meta similar", text: it.similar || "", title: it.similar || "" }) : null,
      el("div", { class: "meta", text: metaBits.join(" · "), title: metaBits.join(" · ") }),
      el("div", { class: "actions" }, el("div", { class: "actions-row" }, likeB, ngB, moreMenu(exB, hB, memoB,
        el("button", { text: "あとで見る", onclick: () => bookmark({kind:"channel", id:it.user_id, login:it.user_login, name:it.user_name, thumbnail:it.thumbnail}) })) ))));
}

// ---------------- レイド先 ----------------

async function openRaid() {
  $("raid").classList.remove("hidden");
  $("raidMeta").textContent = "読み込んでいます…";
  $("raidList").replaceChildren();
  const r = await safeInvoke("raid_candidates", {}, "レイド先の候補を読めませんでした");
  if (r === FAILED) { $("raidMeta").textContent = ""; return; }
  const bits = [];
  if (!r.logged_in) bits.push("ログインしていないので、フォロー中の配信と自分の配信の状態は見ていません");
  else if (r.self_live === true) bits.push(`配信中です${r.self_game ? `(${r.self_game})` : ""}`);
  else if (r.self_live === false) bits.push("いまは配信していません");
  else bits.push("自分の配信中かを確かめられませんでした");
  if (r.followed_error) bits.push(`フォロー中の配信を読めませんでした: ${r.followed_error}`);
  bits.push(`基準にした視聴者数: ${r.min_viewers}〜${r.max_viewers} 人`);
  bits.push(`候補 ${r.items.length} 件`);
  $("raidMeta").textContent = bits.join(" · ");
  if (!r.items.length) {
    $("raidList").replaceChildren(el("span", { class: "muted", text: "いま候補になる日本語の配信がありません。「⟳ 更新」で一覧を取り直してから、もう一度開いてみてください。" }));
    return;
  }
  $("raidList").replaceChildren(...r.items.map((c) => el("div", { class: "raid-row" },
    el("span", { class: "raid-viewers", text: `${c.viewer_count} 人` }),
    el("div", { class: "raid-main" },
      el("div", { class: "raid-name" }, c.user_name + " ",
        c.user_login.toLowerCase() !== c.user_name.toLowerCase() ? el("span", { class: "login", text: c.user_login }) : null),
      el("div", { class: "raid-sub", title: c.title, text: [c.game_name || "カテゴリーなし", uptime(c.started_at), c.reasons.join("・"), c.memo ? `メモ: ${c.memo}` : ""].filter(Boolean).join(" · ") })),
    el("button", { text: "Twitch で開く", onclick: () => openChannel(c.user_id, c.user_login) }),
    el("button", { text: "/raid をコピー", title: `「/raid ${c.user_login}」をコピーします。Twitch のチャットに貼り付けて送るとレイドできます`, onclick: () => copyRaid(c) }))));
}
async function copyRaid(c) {
  const cmd = `/raid ${c.user_login}`;
  let ok = false;
  try {
    await navigator.clipboard.writeText(cmd);
    ok = true;
  } catch (_) {
    // 画面が前に出ていないときなどは、選んでコピーする古いやり方で試す
    const ta = el("textarea", { readonly: "", style: "position:fixed;left:-9999px;top:0" });
    ta.value = cmd;
    document.body.append(ta);
    ta.select();
    try { ok = document.execCommand("copy"); } catch (_) { ok = false; }
    ta.remove();
  }
  toast(ok ? `「${cmd}」をコピーしました。Twitch のチャットに貼り付けて送るとレイドできます` : `コピーできませんでした。Twitch のチャットに「${cmd}」と入力してください`);
}
$("openRaid").addEventListener("click", openRaid);
$("raidReload").addEventListener("click", openRaid);
$("raidClose").addEventListener("click", () => $("raid").classList.add("hidden"));

// 配信者のメモを書く画面を開く。保存したら onSaved(新しいメモ) を呼ぶ
let memoTarget = null;
let memoReturnFocus = null;
function editMemo(c, onSaved) {
  memoTarget = { ...c, onSaved };
  memoReturnFocus = document.activeElement;
  $("memoTitle").textContent = `メモ: ${c.name}`;
  $("memoInput").value = c.memo || "";
  $("memoDialog").classList.remove("hidden");
  $("memoInput").focus();
  $("memoInput").select();
}
function closeMemo() {
  $("memoDialog").classList.add("hidden");
  memoTarget = null;
  if (memoReturnFocus && memoReturnFocus.isConnected) memoReturnFocus.focus();
  memoReturnFocus = null;
}
async function saveMemo() {
  const c = memoTarget;
  if (!c) return;
  const r = await safeInvoke("set_memo", { userId: c.user_id, login: c.login, name: c.name, memo: $("memoInput").value }, "メモを保存できませんでした");
  if (r === FAILED) return;
  closeMemo();
  toast(r ? "メモを保存しました" : "メモを消しました");
  if (c.onSaved) c.onSaved(r);
}
$("memoSave").addEventListener("click", saveMemo);
$("memoCancel").addEventListener("click", closeMemo);
$("memoInput").addEventListener("keydown", (ev) => { if (ev.key === "Enter" && !ev.isComposing) { ev.preventDefault(); saveMemo(); } });

async function bookmark(item) {
  settings.bookmarks = settings.bookmarks || [];
  if (settings.bookmarks.some(x => x.kind === item.kind && x.id === item.id)) { toast("あとで見るに登録済みです"); return; }
  settings.bookmarks.push(item);
  const ok = await saveNow();
  renderBookmarks();
  if (ok) toast("あとで見るに保存しました");
}
function renderBookmarks() {
  const box = $("bookmarks"); if (!box || !settings) return;
  const rows = [...(settings.bookmarks || [])].sort((a,b) => Number(currentLiveIds.has(b.id)) - Number(currentLiveIds.has(a.id)));
  box.replaceChildren(...rows.map((b) => el("div", {class:"person"}, el("span", {text:(b.kind === "video" ? "ビデオ: " : currentLiveIds.has(b.id) ? "配信中: " : "配信者: ") + (b.title || b.name || b.id)}), el("button", {text:"開く", onclick:()=>b.kind === "video" ? (b.url && b.url.includes("clips.twitch.tv") ? openClip(b.url) : openVideo(b.id)) : openChannel(b.id,b.login)}), el("button", {text:"削除", onclick:()=>{settings.bookmarks = (settings.bookmarks || []).filter(x => !(x.kind === b.kind && x.id === b.id));saveNow();renderBookmarks();}}))));
}

// ♥・非表示を付ける・外す。できたら true を返す(失敗したときは理由を知らせる)。
async function setMark(it, mark) {
  // カードから押したときは、その配信のカテゴリーとタグも残す(「♥ と似ている順」の材料)
  const r = await safeInvoke("set_mark", {
    userId: it.user_id, login: it.user_login, name: it.user_name, mark,
    gameId: it.game_id ?? null, gameName: it.game_name ?? null, tags: it.tags ?? null,
  }, "変更できませんでした");
  if (r === FAILED) return false;
  if (mark < 0) {
    toast(`${it.user_name} を非表示にしました`, { label: "設定で確認", onClick: () => openSettingsAt("disliked", it.user_id) });
  } else {
    toast(mark > 0 ? `${it.user_name} を ♥ にしました` : `${it.user_name} の ♥ を外しました`);
  }
  if (!$("settings").classList.contains("hidden")) renderPeople();
  refreshLikedNext(true);
  return true;
}

// カテゴリーを除外する。できたら true を返す(失敗したときは理由を知らせる)。
async function excludeGame(id, name) {
  const s = await safeInvoke("exclude_game", { id, name }, "除外できませんでした");
  if (s === FAILED) return false;
  settings = s;
  toast(`カテゴリー「${name}」を除外しました`, { label: "設定で確認", onClick: () => openSettingsAt("exgames", id) });
  renderSettings();
  return true;
}

// 設定を開いて、除外したカテゴリー・非表示にしたチャンネルの一覧の該当する行まで送り、光らせる(そこから戻せる)
async function openSettingsAt(kind, id) {
  $("settings").classList.remove("hidden");
  renderSettings();
  renderStorage();
  renderSounds();
  renderAbout();
  await renderPeople();
  let box = $("exGames");
  if (kind === "disliked") {
    box = $("dislikedList");
    box.classList.remove("hidden");
    $("dislikedToggle").textContent = "閉じる";
  }
  const row = [...box.querySelectorAll("[data-id]")].find((r) => r.dataset.id === id);
  (row || box).scrollIntoView({ block: "center" });
  if (row) {
    row.classList.remove("flash");
    void row.offsetWidth;
    row.classList.add("flash");
  }
}

// ---------------- タグのメニュー ----------------

function tagMenu(ev, tag) {
  ev.stopPropagation();
  const m = $("tagmenu");
  m.replaceChildren(
    el("button", { text: `「${tag}」が付いた配信だけ出す`, onclick: () => addTag("include_tags", tag) }),
    el("button", { text: `「${tag}」が付いた配信を出さない`, onclick: () => addTag("exclude_tags", tag) }),
    el("button", { text: isFollowedTag(tag) ? `「${tag}」のフォローを外す` : `「${tag}」をフォローする`, onclick: () => { $("tagmenu").classList.add("hidden"); toggleFollowTag(tag); } }));
  // キーボードで押したときは、押した位置の代わりにタグの位置に出す
  let x = ev.clientX, y = ev.clientY;
  if (!x && !y && ev.target instanceof HTMLElement) { const r = ev.target.getBoundingClientRect(); x = r.left; y = r.bottom; }
  m.style.left = Math.min(x, window.innerWidth - 280) + "px";
  m.style.top = Math.min(y, window.innerHeight - 130) + "px";
  m.classList.remove("hidden");
  m.querySelector("button")?.focus();
}
document.addEventListener("click", () => $("tagmenu").classList.add("hidden"));

function addTag(key, tag) {
  $("tagmenu").classList.add("hidden");
  if (!settings[key].some((t) => t.toLowerCase() === tag.toLowerCase())) settings[key].push(tag);
  const other = key === "include_tags" ? "exclude_tags" : "include_tags";
  settings[other] = settings[other].filter((t) => t.toLowerCase() !== tag.toLowerCase());
  saveThenToast(key === "include_tags" ? `タグ「${tag}」で絞りました` : `タグ「${tag}」を除外しました`);
}

// 設定を保存し、保存できたときだけ知らせを出す(保存できなかったときは、saveNow が理由を知らせる)
async function saveThenToast(msg, action) {
  if (await saveNow()) toast(msg, action);
}

// ---------------- カテゴリー・タグのフォロー ----------------

function toggleFollowGame(game) {
  if (!game || !game.id) return;
  const i = settings.followed_games.findIndex((g) => g.id === game.id);
  if (i >= 0) {
    settings.followed_games.splice(i, 1);
    saveThenToast(`「${game.name}」のフォローを外しました`);
  } else {
    settings.followed_games.push({ id: game.id, name: game.name });
    // フォローと除外は両立させない。
    settings.excluded_games = settings.excluded_games.filter((g) => g.id !== game.id);
    saveThenToast(`「${game.name}」をフォローしました`);
  }
}

function toggleFollowTag(tag) {
  const i = settings.followed_tags.findIndex((t) => t.toLowerCase() === tag.toLowerCase());
  if (i >= 0) {
    settings.followed_tags.splice(i, 1);
    saveThenToast(`タグ「${tag}」のフォローを外しました`);
  } else {
    settings.followed_tags.push(tag);
    saveThenToast(`タグ「${tag}」をフォローしました`);
  }
}

// カテゴリーの除外の登録・解除。登録すると、そのカテゴリーの配信は一覧に出なくなる。
// 保存時の normalize でも行われるが、画面の表示をすぐ合わせるため、フォローからも外す。
function toggleExcludeGame(game) {
  if (!game || !game.id) return;
  const i = settings.excluded_games.findIndex((g) => g.id === game.id);
  if (i >= 0) {
    settings.excluded_games.splice(i, 1);
    saveThenToast(`カテゴリー「${game.name}」の除外を外しました`);
  } else {
    settings.excluded_games.push({ id: game.id, name: game.name });
    settings.followed_games = settings.followed_games.filter((g) => g.id !== game.id);
    saveThenToast(`カテゴリー「${game.name}」を除外しました(一覧に出しません)`,
      { label: "設定で確認", onClick: () => { $("cats").classList.add("hidden"); openSettingsAt("exgames", game.id); } });
  }
}


// ---------------- カテゴリー名の入力補助 ----------------

// 入力に合わせて Search Categories の候補を listEl に出し、選ぶと onPick(カテゴリー) を呼ぶ。
function attachAutocomplete(input, listEl, onPick) {
  let timer = null;
  const hide = () => listEl.classList.add("hidden");
  input.addEventListener("input", () => {
    clearTimeout(timer);
    const q = input.value.trim();
    if (!q) { hide(); return; }
    timer = setTimeout(async () => {
      try {
        const items = await invoke("search_categories", { query: q });
        listEl.replaceChildren();
        if (!items.length) { hide(); return; }
        for (const c of items.slice(0, 10)) {
          const art = catArt(c, 26, 35);
          const img = art.startsWith("https://static-cdn.jtvnw.net/") ? el("img", { src: art, alt: "" }) : null;
          if (img) img.addEventListener("error", () => img.remove());
          const row = el("div", { class: "ac-item" }, img, el("span", { text: c.name }));
          row.addEventListener("mousedown", (e) => { e.preventDefault(); hide(); onPick(c); });
          listEl.append(row);
        }
        listEl.classList.remove("hidden");
      } catch (e) { warn(e); hide(); }
    }, 250);
  });
  input.addEventListener("blur", () => setTimeout(hide, 150));
  input.addEventListener("keydown", (e) => {
    // 候補が出ているときは候補だけを閉じる(画面ごと閉じないように)
    if (e.key === "Escape" && !listEl.classList.contains("hidden")) { e.preventDefault(); hide(); }
  });
}

// ---------------- カテゴリー画面 ----------------

function catArt(c, w, h) {
  return (c.box_art_url || "")
    .replace("{width}", String(w)).replace("{height}", String(h))
    .replace(/-\d+x\d+\./, `-${w}x${h}.`);
}

function catRow(c) {
  const followed = isFollowedGame(c.id);
  const excluded = isExcludedGame(c.id);
  const art = catArt(c, 52, 70);
  const img = art.startsWith("https://static-cdn.jtvnw.net/") ? el("img", { src: art, alt: "" }) : null;
  if (img) img.addEventListener("error", () => img.remove());
  return el("div", { class: "cat" + (excluded ? " excluded" : "") }, img, el("span", { text: c.name }),
    el("button", {
      class: followed ? "onb" : "", text: followed ? "★ フォロー中" : "☆ フォロー",
      title: "好きなカテゴリーに入れます(探すときの近道・優先表示・開始の通知に使います。「好きなカテゴリーで検索」をオンにすると、入れたカテゴリーの配信だけに絞ります)",
      onclick: () => toggleFollowGame({ id: c.id, name: c.name }),
    }),
    el("button", {
      class: excluded ? "ngb" : "", text: excluded ? "除外をやめる" : "カテゴリーを除外",
      title: "除外すると、そのカテゴリーの配信を一覧に出しません",
      onclick: () => toggleExcludeGame({ id: c.id, name: c.name }),
    }),
    el("button", { text: "このカテゴリーで探す", onclick: () => setBrowse({ game: { id: c.id, name: c.name } }) }));
}

function renderFollowed() {
  const g = settings.followed_games;
  $("followedCats").replaceChildren(...(g.length
    ? g.map((x) => catRow(x))
    : [el("span", { class: "muted", text: "フォロー中のカテゴリーはまだありません" })]));
  const t = settings.followed_tags;
  $("followedTags").replaceChildren(...(t.length
    ? t.map((tag) => el("div", { class: "cat" },
        el("span", { text: `#${tag}` }),
        el("button", { class: "onb", text: "★ フォロー中", onclick: () => toggleFollowTag(tag) }),
        el("button", { text: "このタグで探す", onclick: () => setBrowse({ tag }) })))
    : [el("span", { class: "muted", text: "フォロー中のタグはまだありません(カードのタグから追加できます)" })]));
}

function renderTopCats() {
  if (!topCatsCache) return;
  // 除外したカテゴリーは人気一覧には置かない(下の「除外したカテゴリー」の一覧へ移る)。
  const shown = topCatsCache.filter((c) => !isExcludedGame(c.id));
  $("topCats").replaceChildren(...(shown.length
    ? shown.map((c) => catRow(c))
    : [el("span", { class: "muted", text: "人気のカテゴリーは、すべて除外しています" })]));
}

// 除外したカテゴリーの一覧。カテゴリー画面の一番下に、折りたたんで格納する。
function renderExcludedCats() {
  if (!settings) return;
  const ex = [...settings.excluded_games].sort(byAddedDesc);
  $("exCatsCount").textContent = `(${ex.length} 件・新しく入れた順)`;
  $("excludedCats").replaceChildren(...(ex.length
    ? ex.map((g) => el("div", { class: "cat" },
        el("span", { text: g.name }),
        newMark(g.added_at),
        addedLabel(g.added_at),
        el("button", { text: "除外をやめる", onclick: () => toggleExcludeGame(g) })))
    : [el("span", { class: "muted", text: "除外したカテゴリーはまだありません" })]));
}

$("exCatsToggle").addEventListener("click", () => {
  const nowHidden = $("excludedCats").classList.toggle("hidden");
  $("exCatsToggle").textContent = nowHidden ? "展開" : "閉じる";
});

function renderCatFind() {
  if (!lastCatFind) return;
  const box = $("catFindResults");
  box.replaceChildren();
  if (!lastCatFind.length) box.append(el("span", { class: "muted", text: "見つかりませんでした" }));
  for (const c of lastCatFind) box.append(catRow(c));
}

async function searchCatsOverlay() {
  const q = $("catFindQuery").value.trim();
  if (!q) return;
  const box = $("catFindResults");
  box.replaceChildren(el("span", { class: "muted", text: "検索中…" }));
  try {
    lastCatFind = await invoke("search_categories", { query: q });
    renderCatFind();
  } catch (e) {
    box.replaceChildren(el("span", { class: "error", text: String(e) }));
  }
}

async function openCats() {
  $("cats").classList.remove("hidden");
  renderFollowed();
  renderExcludedCats();
  if (!topCatsCache) {
    const box = $("topCats");
    box.replaceChildren(el("span", { class: "muted", text: "読み込み中…" }));
    try {
      topCatsCache = await invoke("top_categories");
    } catch (e) {
      box.replaceChildren(el("span", { class: "error", text: String(e) }));
      return;
    }
  }
  renderTopCats();
}

$("openCats").addEventListener("click", openCats);
$("catsClose").addEventListener("click", () => $("cats").classList.add("hidden"));
$("cats").addEventListener("click", (e) => { if (e.target.id === "cats") $("cats").classList.add("hidden"); });
$("catFindBtn").addEventListener("click", searchCatsOverlay);
$("catFindQuery").addEventListener("keydown", (e) => { if (e.key === "Enter") searchCatsOverlay(); });
attachAutocomplete($("catFindQuery"), $("catFindSuggest"), (c) => {
  $("catFindQuery").value = c.name;
  lastCatFind = [c];
  renderCatFind();
});

// ---------------- カテゴリー・タグから探す ----------------

async function setBrowse(b) {
  // 除外したカテゴリーをあえて探すときは、先に除外を外す(除外したままだと1件も出ない)。
  if (b && b.game && isExcludedGame(b.game.id)) {
    settings.excluded_games = settings.excluded_games.filter((g) => g.id !== b.game.id);
    saveNow();
  }
  browse = b;
  try {
    await invoke("set_browse", {
      gameId: b && b.game ? b.game.id : null,
      gameName: b && b.game ? b.game.name : null,
      tag: b && b.tag ? b.tag : null,
    });
  } catch (e) {
    toast(String(e));
  }
  renderBrowseBar();
  if (b) switchTab("live");
  $("cats").classList.add("hidden");
  shown = 0;
  loadStreams(true);
}

function renderBrowseBar() {
  const bar = $("browseBar");
  if (!browse) {
    bar.classList.add("hidden");
    bar.replaceChildren();
    return;
  }
  const label = browse.game ? `カテゴリー「${browse.game.name}」` : `タグ「${browse.tag}」`;
  bar.replaceChildren(
    el("span", { text: `${label} の配信を探しています(通常のフィルターと併用しています)` }),
    el("button", { text: "解除", onclick: () => setBrowse(null) }));
  bar.classList.remove("hidden");
}

// ---------------- メイン画面のカテゴリー検索・タグ ----------------

let lastMainCatFind = null;

function mainCatRow(c) {
  const followed = isFollowedGame(c.id);
  const excluded = isExcludedGame(c.id);
  const art = catArt(c, 52, 70);
  const img = art.startsWith("https://static-cdn.jtvnw.net/") ? el("img", { src: art, alt: "" }) : null;
  if (img) img.addEventListener("error", () => img.remove());
  return el("div", { class: "cat" + (excluded ? " excluded" : "") }, img, el("span", { text: c.name }),
    el("button", {
      class: followed ? "onb" : "", text: followed ? "★ フォロー中" : "☆ フォロー",
      title: "好きなカテゴリーに入れます(探すときの近道・優先表示・開始の通知に使います。「好きなカテゴリーで検索」をオンにすると、入れたカテゴリーの配信だけに絞ります)",
      onclick: () => toggleFollowGame({ id: c.id, name: c.name }),
    }),
    el("button", {
      class: excluded ? "ngb" : "", text: excluded ? "除外をやめる" : "カテゴリーを除外",
      title: "除外すると、そのカテゴリーの配信を一覧に出しません",
      onclick: () => toggleExcludeGame({ id: c.id, name: c.name }),
    }),
    el("button", { text: "このカテゴリーで探す", onclick: () => setBrowse({ game: { id: c.id, name: c.name } }) }));
}

function renderMainCatResults() {
  const box = $("mainCatResults");
  if (!lastMainCatFind) {
    box.classList.add("hidden");
    box.replaceChildren();
    return;
  }
  box.replaceChildren(mainCatHead(lastMainCatFind.length ? `検索結果 ${lastMainCatFind.length} 件` : "見つかりませんでした"));
  for (const c of lastMainCatFind) box.append(mainCatRow(c));
  box.classList.remove("hidden");
}

// 検索結果の一覧の見出し。「閉じる」で一覧を片付ける(入力欄の文字は残す)。
function mainCatHead(text, cls) {
  return el("div", { class: "cat-head" },
    el("span", { class: cls || "muted", text }),
    el("button", { text: "閉じる", title: "検索結果の一覧を閉じます", onclick: () => { lastMainCatFind = null; renderMainCatResults(); } }));
}

async function searchMainCats() {
  const q = $("mainCatQuery").value.trim();
  if (!q) return;
  const box = $("mainCatResults");
  box.classList.remove("hidden");
  box.replaceChildren(el("span", { class: "muted", text: "検索中…" }));
  try {
    lastMainCatFind = await invoke("search_categories", { query: q });
    renderMainCatResults();
  } catch (e) {
    lastMainCatFind = null;
    box.replaceChildren(mainCatHead(String(e), "error"));
  }
}

$("mainCatSearch").addEventListener("click", searchMainCats);
$("mainCatQuery").addEventListener("keydown", (e) => { if (e.key === "Enter") searchMainCats(); });
attachAutocomplete($("mainCatQuery"), $("mainCatSuggest"), (c) => {
  $("mainCatQuery").value = c.name;
  lastMainCatFind = [c];
  renderMainCatResults();
});

function mainTagInput(inputId, key) {
  $(inputId).addEventListener("keydown", (e) => {
    if (e.key !== "Enter") return;
    const v = e.target.value.trim().replace(/^#/, "");
    if (v) addTag(key, v);
    e.target.value = "";
  });
}
mainTagInput("mainIncTag", "include_tags");
mainTagInput("mainExTag", "exclude_tags");

// メイン画面のタグのチップ(設定画面のチップと同じ内容を出す)
function renderFindTags() {
  if (!settings) return;
  const s = settings;
  const group = (label, tags, key) => tags.length
    ? [el("span", { class: "muted", text: label }), ...tags.map((t) => chip(t, () => { s[key] = s[key].filter((x) => x !== t); saveNow(); }))]
    : [];
  $("mainIncTags").replaceChildren(...group("含む:", s.include_tags, "include_tags"));
  $("mainExTags").replaceChildren(...group("除外:", s.exclude_tags, "exclude_tags"));
}

// ---------------- 設定 ----------------

function renderAccount() {
  const a = $("account");
  if (!a) return;
  if (status.no_login) {
    a.replaceChildren(el("span", { text: "ログインなしで使っています(data フォルダに client_secret.txt があるため)。" }),
      el("p", { class: "muted", text: "ログインして使うときは、アプリを終了して client_secret.txt を data フォルダから出し、client_id.txt を「公開」タイプのアプリの Client ID にしてから起動します。" }));
  } else if (status.logged_in) {
    a.replaceChildren(el("span", { text: `${status.login} でログイン中  ` }),
      el("button", { text: "ログアウト", onclick: () => safeInvoke("logout", {}, "ログアウトできませんでした") }));
  } else {
    a.replaceChildren(el("span", { text: "ログインしていません" }));
  }
  // ログインなしでは使えない設定は、押せなくして理由を出す(設定の値そのものは変えない)
  const off = !!status.no_login;
  for (const id of ["hideFollowed", "liveQuiet", "liveSlow", "liveInterval"]) $(id).disabled = off;
  $("noLoginFollow").classList.toggle("hidden", !off);
  $("noLoginLive").classList.toggle("hidden", !off);
}

function chip(text, onRemove, title) {
  return el("span", { class: "chip", title: title || "" }, text, el("button", { text: "×", title: "外す", onclick: onRemove }));
}

function renderSettings() {
  if (!settings) return;
  const s = settings;
  for (const cb of document.querySelectorAll("[data-lang]")) cb.checked = s.languages.includes(cb.dataset.lang);
  $("otherLangs").value = s.languages.filter((l) => !["ja", "en", "zh"].includes(l)).join(", ");
  $("minV").value = s.min_viewers;
  $("maxV").value = s.max_viewers;
  $("hideNoCat").checked = s.hide_no_category;
  $("hideFollowed").checked = s.hide_followed;
  $("interval").value = s.interval_min;
  $("notifyFav").checked = s.notify_fav;
  $("notifyNew").checked = s.notify_new;
  $("notifyCat").checked = s.notify_followed_cat;
  $("notifySound").checked = s.notify_sound;
  $("quietStart").value = s.quiet_start ?? 23; $("quietEnd").value = s.quiet_end ?? 7; $("quietMode").value = s.quiet_mode || "sound";
  $("conditionBody").classList.toggle("hidden", !s.search_open);
  // 履歴を残す期間: 無期限 / 1 日 / 日数を指定
  $("keepForever").checked = !!s.history_forever;
  $("keepDay").checked = !s.history_forever && s.history_days <= 1;
  $("keepDays").checked = !s.history_forever && s.history_days > 1;
  // 入力している最中の欄は、保存のあとに書き戻さない
  if (document.activeElement !== $("historyDays")) {
    if (s.history_days > 1) $("historyDays").value = s.history_days;
    else if (!$("historyDays").value) $("historyDays").value = 30;
  }
  const theme = ["light", "dark"].includes(s.theme) ? s.theme : "system";
  for (const r of document.querySelectorAll("[name=theme]")) r.checked = r.value === theme;
  applyTheme(theme);
  if (document.activeElement !== $("browserPath")) $("browserPath").value = s.browser_path || "";
  $("liveQuiet").checked = s.live_quiet;
  $("liveSlow").checked = s.live_slow;
  $("liveInterval").value = s.live_interval_min;
  $("favGames").replaceChildren(...(s.followed_games.length
    ? s.followed_games.map((g) => chip(g.name, () => { s.followed_games = s.followed_games.filter((x) => x.id !== g.id); saveNow(); }))
    : [el("span", { class: "muted", text: "まだありません(カテゴリーの「☆ フォロー」で入ります)" })]));
  renderExGames();
  $("incTags").replaceChildren(...s.include_tags.map((t) => chip(t, () => { s.include_tags = s.include_tags.filter((x) => x !== t); saveNow(); })));
  $("exTags").replaceChildren(...s.exclude_tags.map((t) => chip(t, () => { s.exclude_tags = s.exclude_tags.filter((x) => x !== t); saveNow(); })));
  renderBookmarks();
  renderFindTags();
  renderSummary();
}

// 除外したカテゴリー: 新しく入れた順に、日時と NEW を付けて並べる。「除外をやめる」で一覧に戻す。
function renderExGames() {
  const s = settings;
  const ex = [...s.excluded_games].sort(byAddedDesc);
  $("exGamesCount").textContent = `(${ex.length} 件)`;
  $("exGames").replaceChildren(...(ex.length
    ? ex.map((g) => el("div", { class: "person", "data-id": g.id },
        el("span", { text: g.name }),
        newMark(g.added_at),
        addedLabel(g.added_at),
        el("button", { text: "除外をやめる", title: "除外をやめて、このカテゴリーの配信を一覧に出します", onclick: () => {
          s.excluded_games = s.excluded_games.filter((x) => x.id !== g.id);
          saveThenToast(`カテゴリー「${g.name}」の除外を外しました`);
        } })))
    : [el("span", { class: "muted", text: "まだありません(カードの「カテゴリーを除外」で入ります)" })]));
}

function readForm() {
  const s = settings;
  const langs = [...document.querySelectorAll("[data-lang]")].filter((c) => c.checked).map((c) => c.dataset.lang);
  for (const l of $("otherLangs").value.split(/[,、\s]+/)) if (l.trim()) langs.push(l.trim().toLowerCase());
  s.languages = [...new Set(langs)];
  s.min_viewers = Math.max(0, parseInt($("minV").value, 10) || 0);
  s.max_viewers = Math.max(0, parseInt($("maxV").value, 10) || 0);
  s.hide_no_category = $("hideNoCat").checked;
  s.hide_followed = $("hideFollowed").checked;
  s.interval_min = parseInt($("interval").value, 10) || 10;
  s.notify_fav = $("notifyFav").checked;
  s.notify_new = $("notifyNew").checked;
  s.notify_followed_cat = $("notifyCat").checked;
  s.notify_sound = $("notifySound").checked;
  s.quiet_start = Math.max(0, Math.min(23, parseInt($("quietStart").value, 10) || 0));
  s.quiet_end = Math.max(0, Math.min(23, parseInt($("quietEnd").value, 10) || 0));
  s.quiet_mode = $("quietMode").value;
  s.history_forever = $("keepForever").checked;
  if ($("keepDay").checked) s.history_days = 1;
  else if ($("keepDays").checked) s.history_days = Math.min(3650, Math.max(2, parseInt($("historyDays").value, 10) || 30));
  const themeOn = document.querySelector("[name=theme]:checked");
  if (themeOn) s.theme = themeOn.value;
  s.browser_path = $("browserPath").value.trim().replace(/^"+|"+$/g, "").trim();
  s.live_quiet = $("liveQuiet").checked;
  s.live_slow = $("liveSlow").checked;
  s.live_interval_min = parseInt($("liveInterval").value, 10) || 30;
}

// 設定を保存する。保存できたら true を返す。
// 保存できなかったときは理由を知らせ、画面の設定を保存されている中身に戻す(保存していない変更が、効いているように見えないように)。
async function saveNow() {
  clearTimeout(saveTimer);
  saveTimer = null;
  let ok = true;
  try {
    settings = await invoke("save_settings", { settings });
  } catch (e) {
    ok = false;
    toast("保存できませんでした: " + e);
    try { settings = await invoke("get_settings"); } catch (e2) { warn(e2); }
  }
  renderSettings();
  renderMainCatResults();
  if (!$("cats").classList.contains("hidden")) {
    renderFollowed();
    renderTopCats();
    renderCatFind();
    renderExcludedCats();
  }
  if (ok) {
    $("saved").textContent = "保存しました";
    setTimeout(() => ($("saved").textContent = ""), 1500);
  }
  return ok;
}
function saveSoon() {
  readForm();
  clearTimeout(saveTimer);
  saveTimer = setTimeout(saveNow, 900);
}

for (const id of ["minV", "maxV", "interval", "historyDays", "otherLangs", "liveInterval", "quietStart", "quietEnd", "browserPath"]) $(id).addEventListener("input", saveSoon);
$("quietMode").addEventListener("change", saveSoon);
$("conditionToggle").addEventListener("click", () => { settings.search_open = !settings.search_open; renderConditionChips(); saveNow(); });
$("density").addEventListener("click", (e) => { const d = e.target.dataset.density; if (!d) return; settings.card_density = d; renderConditionChips(); saveNow(); });
$("presetSave").addEventListener("click", () => {
  const name = $("presetName").value.trim(); if (!name) { toast("プリセット名を入力してください"); return; }
  settings.presets = settings.presets || [];
  const preset = { name, min_viewers: settings.min_viewers, max_viewers: settings.max_viewers, languages: [...settings.languages], fav_only: settings.fav_only, include_tags: [...settings.include_tags], exclude_tags: [...settings.exclude_tags], sort: $("sort").value };
  const i = settings.presets.findIndex(p => p.name === name); if (i >= 0) settings.presets[i] = preset; else settings.presets.push(preset);
  $("presetName").value = ""; saveThenToast(`「${name}」を保存しました`);
});
$("presetSelect").addEventListener("change", () => { const p = settings.presets?.[Number($("presetSelect").value)]; if (!p) return; Object.assign(settings, { min_viewers:p.min_viewers, max_viewers:p.max_viewers, languages:p.languages, fav_only:p.fav_only, include_tags:p.include_tags, exclude_tags:p.exclude_tags }); $("sort").value = p.sort || "recommended"; renderSettings(); saveNow(); });
// プリセットの削除は確かめずに行うので、少しのあいだ「元に戻す」で戻せるようにする
$("presetDelete").addEventListener("click", async () => {
  const sel = $("presetSelect").value;
  const i = Number(sel);
  if (sel === "" || !settings.presets || !settings.presets[i]) { toast("削除するプリセットを選んでください"); return; }
  const [removed] = settings.presets.splice(i, 1);
  renderPresets();
  await saveThenToast(`プリセット「${removed.name}」を削除しました`, { label: "元に戻す", onClick: async () => {
    settings.presets = settings.presets || [];
    // 同じ名前で保存し直していたら、戻さない(新しい方を消さないように)
    if (settings.presets.some(p => p.name === removed.name)) { toast(`「${removed.name}」は保存し直されているので、戻しませんでした`); return; }
    settings.presets.splice(Math.min(i, settings.presets.length), 0, removed);
    renderPresets();
    await saveThenToast(`プリセット「${removed.name}」を戻しました`);
  } });
});
for (const id of ["hideNoCat", "hideFollowed", "notifyFav", "notifyNew", "notifyCat", "notifySound", "liveQuiet", "liveSlow"]) $(id).addEventListener("change", () => { readForm(); saveNow(); });

// 日数の欄に入力したら、「日数を指定」を選んだことにする
$("historyDays").addEventListener("input", () => { $("keepDays").checked = true; saveSoon(); });
for (const id of ["keepDay", "keepDays", "keepForever"]) $(id).addEventListener("change", () => { readForm(); saveNow(); });
// 見た目は、保存の返事を待たずにその場で切り替える
for (const id of ["themeSystem", "themeLight", "themeDark"]) $(id).addEventListener("change", () => { applyTheme($(id).value); readForm(); saveNow(); });

// 通知の音源の枠。入っているかどうかを出す(音源は利用者が自分でフォルダに入れる)
async function renderSounds() {
  try {
    const slots = await invoke("sound_slots");
    $("soundSlots").replaceChildren(...slots.map((x) => el("div", { class: "person" },
      el("span", { text: x.label }),
      el("code", { text: x.file }),
      el("span", { class: x.present ? "slot-on" : "when", text: x.present ? "入っています" : "空" }))));
  } catch (e) {
    $("soundSlots").replaceChildren(el("span", { class: "error", text: String(e) }));
  }
}
$("openSounds").addEventListener("click", async () => {
  try {
    const dir = await invoke("open_sounds_dir");
    toast("フォルダを開きました: " + dir);
  } catch (e) {
    toast("フォルダを開けませんでした: " + e);
  }
});
$("reloadSounds").addEventListener("click", renderSounds);

// このアプリについて(版とライセンス)
let aboutCache = null;
async function loadAbout() {
  if (!aboutCache) aboutCache = await invoke("about");
  return aboutCache;
}
async function renderAbout() {
  try { $("appVersion").textContent = " バージョン " + (await loadAbout()).version; } catch (e) { warn(e); }
}
$("showLicense").addEventListener("click", async () => {
  try {
    const a = await loadAbout();
    $("licenseOwn").textContent = a.license;
    $("licenseThird").textContent = a.third_party;
    $("licenses").classList.remove("hidden");
  } catch (e) {
    toast("ライセンスを読めませんでした: " + e);
  }
});
$("licensesClose").addEventListener("click", () => $("licenses").classList.add("hidden"));

// Windows の起動時に自動で起動する(設定ファイルではなく、Windows の登録をそのまま読み書きする)。
// この機能が無い版では null が返るので、項目を出さない。
async function renderAutostart() {
  try {
    const on = await invoke("get_autostart");
    $("autostartSection").classList.toggle("hidden", on === null);
    $("autostart").checked = !!on;
  } catch (e) { warn(e); }
}
$("autostart").addEventListener("change", async () => {
  const want = $("autostart").checked;
  try {
    const now = await invoke("set_autostart", { enable: want });
    $("autostart").checked = now;
    toast(now ? "Windows の起動時に自動で起動するようにしました" : "自動起動をやめました");
  } catch (e) {
    $("autostart").checked = !want;
    toast(String(e));
  }
});

function fmtBytes(n) {
  if (n >= 1024 * 1024 * 1024) return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
  if (n >= 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  return `${Math.ceil(n / 1024)} KB`;
}
async function renderStorage() {
  try {
    const i = await invoke("storage_info");
    $("storageInfo").textContent = `${fmtBytes(i.history_bytes)}(配信者 ${i.channels.toLocaleString("ja-JP")} 人・配信の記録 ${i.sessions.toLocaleString("ja-JP")} 件)`;
  } catch (e) {
    $("storageInfo").textContent = String(e);
  }
}
for (const cb of document.querySelectorAll("[data-lang]")) cb.addEventListener("change", () => { readForm(); saveNow(); });

async function renderPeople() {
  const liked = await safeInvoke("list_marked", { mark: 1 }, "♥ の配信者の一覧を読めませんでした");
  const ng = await safeInvoke("list_marked", { mark: -1 }, "非表示にしたチャンネルの一覧を読めませんでした");
  if (liked === FAILED || ng === FAILED) return;
  // 次はいつ頃: 前は ♥ の人数分だけ履歴を読んでいた。まとめて 1 回で読む(記録が少ない人には出さない)
  await refreshLikedNext(true);
  const nextById = new Map(likedNext.map(n => [n.user_id, n]));
  for (const c of liked) {
    const n = nextById.get(c.user_id);
    c.usual = n ? `次はいつ頃: ${nextLabel(n)}` : "";
  }
  const row = (c, label, mark) => el("div", { class: "person", "data-id": c.user_id },
    el("span", {}, c.name + (c.login.toLowerCase() !== c.name.toLowerCase() ? ` (${c.login})` : "") + (c.usual ? ` · ${c.usual}` : "") + (c.last_seen ? ` · 最後に見た ${new Date(c.last_seen*1000).toLocaleDateString("ja-JP")}` : ""),
      c.memo ? el("span", { class: "memo", text: ` · メモ: ${c.memo}` }) : null),
    newMark(c.marked_at),
    addedLabel(c.marked_at),
    el("button", { text: "履歴", onclick: () => openHistory(c.user_id) }),
    el("button", { text: "メモ", onclick: () => editMemo(c, () => renderPeople()) }),
    el("button", { text: label, onclick: async () => {
      const r = await safeInvoke("set_mark", { userId: c.user_id, login: c.login, name: c.name, mark }, "変更できませんでした");
      if (r !== FAILED) renderPeople();
    } }));
  $("likedList").replaceChildren(...(liked.length ? liked.map((c) => row(c, "♥ を外す", 0)) : [el("span", { class: "muted", text: "まだいません" })]));
  $("dislikedList").replaceChildren(...(ng.length ? ng.map((c) => row(c, "表示に戻す", 0)) : [el("span", { class: "muted", text: "まだいません" })]));
  $("likedCount").textContent = `(${liked.length} 人)`;
  $("dislikedCount").textContent = `(${ng.length} 人)`;
}

// ♥・✕ の配信者一覧は、普段は折りたたんで格納する
for (const [btnId, listId] of [["likedToggle", "likedList"], ["dislikedToggle", "dislikedList"]]) {
  $(btnId).addEventListener("click", () => {
    const nowHidden = $(listId).classList.toggle("hidden");
    $(btnId).textContent = nowHidden ? "展開" : "閉じる";
  });
}

$("openSettings").addEventListener("click", () => {
  $("settings").classList.remove("hidden");
  renderSettings();
  renderPeople();
  renderStorage();
  renderSounds();
  renderAbout();
  renderAutostart();
});
$("testNotify").addEventListener("click", async () => {
  // 送り終わってから知らせる(送れなかったときは理由を出す)
  if (await safeInvoke("test_notification", {}, "通知を送れませんでした") !== FAILED) toast("通知を送りました");
});
$("closeSettings").addEventListener("click", () => {
  if (saveTimer) { readForm(); saveNow(); }
  $("settings").classList.add("hidden");
});

// ---------------- 履歴 ----------------

async function openHistory(userId) {
  const h = await safeInvoke("channel_history", { userId }, "履歴を読めませんでした");
  if (h === FAILED) return;
  const c = h.channel;
  $("hName").textContent = c ? `${c.name} の履歴` : "履歴";
  $("hMeta").textContent = c
    ? `初めて見つけた日: ${new Date(c.first_seen * 1000).toLocaleDateString("ja-JP")} · 最後に見かけた: ${new Date(c.last_seen * 1000).toLocaleString("ja-JP")}${c.last_game ? `(${c.last_game})` : ""} · 見かけた配信 ${c.sessions} 回 · 開いた回数 ${c.opened_count}`
    : "まだ記録がありません";
  const bars = (box, arr, labels) => {
    const max = Math.max(1, ...arr);
    box.replaceChildren(...arr.map((v, i) => {
      const b = el("div", { class: "b", title: `${labels[i]}: ${v} 回` }, el("span", { text: labels[i] }));
      b.style.height = `${(v / max) * 100}%`;
      // 0 件の棒は色を薄くする(棒ごと透かすと、下の目盛りの字まで薄くなって読みにくい)
      if (!v) b.classList.add("zero");
      return b;
    }));
  };
  bars($("hHours"), h.hours, h.hours.map((_, i) => (i % 3 === 0 ? String(i) : "")));
  bars($("hDays"), h.weekdays, ["月", "火", "水", "木", "金", "土", "日"]);
  const t = $("hTable");
  t.replaceChildren(el("tr", {}, ...["開始", "長さ(見えていた間)", "最大視聴者", "カテゴリー", "タイトル"].map((x) => el("th", { text: x }))));
  if (!h.sessions.length) t.append(el("tr", {}, el("td", { colspan: "5", class: "muted", text: "1回ずつの記録はまだありません" })));
  for (const s of h.sessions) {
    const mins = Math.max(0, Math.round((s.last_seen * 1000 - new Date(s.started_at).getTime()) / 60000));
    t.append(el("tr", {},
      el("td", { text: ymdhm(s.started_at) }),
      el("td", { text: mins >= 60 ? `${Math.floor(mins / 60)}時間${mins % 60}分` : `${mins}分` }),
      el("td", { text: String(s.peak_viewers) }),
      el("td", { text: s.games || "-" }),
      el("td", { text: s.title })));
  }
  $("history").classList.remove("hidden");
}
$("hClose").addEventListener("click", () => $("history").classList.add("hidden"));
$("history").addEventListener("click", (e) => { if (e.target.id === "history") $("history").classList.add("hidden"); });

// ---------------- ログイン ----------------

let loginUri = "";
$("loginBtn").addEventListener("click", async () => {
  $("loginErr").textContent = "";
  try {
    const ds = await invoke("start_login");
    loginUri = ds.verification_uri;
    $("userCode").textContent = ds.user_code;
    $("loginCode").classList.remove("hidden");
  } catch (e) {
    $("loginErr").textContent = String(e);
  }
});
$("reopenLogin").addEventListener("click", (e) => {
  e.preventDefault();
  toast("ブラウザで次のページを開いてください: " + loginUri);
  navigator.clipboard?.writeText(loginUri).catch(warn);
});
for (const a of document.querySelectorAll("[data-ext]")) {
  a.addEventListener("click", (e) => {
    e.preventDefault();
    navigator.clipboard?.writeText(a.dataset.ext).catch(warn);
    toast("アドレスをコピーしました: " + a.dataset.ext);
  });
}

// ---------------- 上のバー ----------------

$("favOnly").addEventListener("change", () => {
  if (!settings) return;
  settings.fav_only = $("favOnly").checked;
  saveNow();
});
$("sort").addEventListener("change", () => { localStorage.setItem("sort", $("sort").value); shown = 0; loadStreams(true); });
let qTimer = null;
$("q").addEventListener("input", () => {
  clearTimeout(qTimer);
  qTimer = setTimeout(() => { shown = 0; loadStreams(true); }, 300);
});

// よく付くタグ(今の一覧の配信で多い順)。押すとタグのメニュー(絞る・除外・フォロー)を出す。
let topTagsOpen = false;
async function loadTopTags() {
  try {
    const list = await invoke("top_tags", { limit: topTagsOpen ? 60 : 25 });
    $("topTags").replaceChildren(...(list.length
      ? list.map(([t, n]) => el("span", { class: "tagcand", title: `今の一覧で ${n} 件の配信に付いています`, onclick: (ev) => tagMenu(ev, t) },
          t, el("span", { class: "n", text: String(n) })))
      : [el("span", { class: "muted", text: "まだありません" })]));
  } catch (e) { warn(e); /* 取得前は空のまま */ }
}
$("topTagsMore").addEventListener("click", () => {
  topTagsOpen = !topTagsOpen;
  $("topTags").classList.toggle("open", topTagsOpen);
  $("topTagsMore").textContent = topTagsOpen ? "閉じる" : "もっと";
  loadTopTags();
});
$("refresh").addEventListener("click", () => safeInvoke("scan_now", {}, "更新を始められませんでした"));
// 自動更新(決まった間隔での取得)のオン・オフ。オフのあいだは「更新」を押したときだけ取得する。
$("autoScan").addEventListener("change", async () => {
  if (!settings) return;
  settings.auto_scan = $("autoScan").checked;
  // 保存できなかったときは、saveNow が理由を知らせ、切り替えを元に戻す
  const ok = await saveNow();
  renderStatus();
  if (ok) toast(settings.auto_scan ? "自動更新をオンにしました(すぐに1回取得します)" : "自動更新をオフにしました。「更新」を押したときだけ取得します");
});
$("more").addEventListener("click", () => loadStreams(false));
document.querySelector("main").addEventListener("scroll", (e) => {
  const m = e.target;
  if (m.scrollTop + m.clientHeight > m.scrollHeight - 400 && !$("more").classList.contains("hidden")) loadStreams(false);
});

// ---------------- はじめ ----------------

(async () => {
  $("sort").value = localStorage.getItem("sort") || "viewers_asc";
  // 知らせの受け取りを先に始める(起動直後の取得が、画面の準備より先に終わっても取りこぼさないように)
  await listen("status", (e) => {
    const was = status;
    status = e.payload;
    renderStatus();
    renderSummary();
    // ログインや取得の開始で、空のときの案内を出し直す
    if (settings && shown === 0 && (canFetch(was) !== canFetch(status) || was.scanning !== status.scanning)) loadStreams(true);
  });
  await listen("streams-updated", () => {
    if (!settings) return;
    renderSummary();
    // 取得中は何度も届くので、一覧はまとめて作り直す
    scheduleReload();
    // タグ候補も、少し間を置いてまとめて取り直す
    clearTimeout(loadTopTags.timer);
    loadTopTags.timer = setTimeout(loadTopTags, 1500);
  });
  await listen("login-result", (e) => {
    if (e.payload.ok) { $("loginCode").classList.add("hidden"); toast("ログインしました"); }
    else $("loginErr").textContent = e.payload.message || "ログインできませんでした";
  });
  settings = await invoke("get_settings");
  status = await invoke("get_status");
  renderStatus();
  renderSettings();
  loadStreams(true);
  loadTopTags();
  renderAutostart();
  // 配信時間と「○分前」の表示を1分ごとに更新する。一覧は作り直さず、文字だけを差し替える
  // (前は 1 分ごとに全部のカードを作り直していて、開いている「…」メニューが閉じた)
  setInterval(() => { if (!document.hidden) { renderStatus(); refreshTimes(); } }, 60000);
})();

document.querySelectorAll(".drawer-nav button").forEach(b=>b.addEventListener("click",()=>{const t=$(b.dataset.goto); if(t) t.scrollIntoView({behavior:"smooth",block:"start"});}));
