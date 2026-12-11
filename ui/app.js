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

function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") e.className = v;
    else if (k === "text") e.textContent = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v);
  }
  for (const c of kids) if (c != null) e.append(c);
  return e;
}

// 画面の下に短い知らせを出す。action({ label, onClick })を渡すと、ボタン付きで少し長く出す。
function toast(msg, action) {
  const t = $("toast");
  t.replaceChildren(el("span", { text: msg }));
  if (action) {
    t.append(el("button", { text: action.label, onclick: () => { t.classList.add("hidden"); action.onClick(); } }));
  }
  t.classList.remove("hidden");
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => t.classList.add("hidden"), action ? 7000 : 2500);
}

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

// ---------------- 状態表示 ----------------

// 配信の一覧を取れる状態か。ログインしているか、ログインなしで使っている(client_secret.txt がある)か
const canFetch = (s) => !!(s.logged_in || s.no_login);

function renderStatus() {
  const s = status;
  const st = $("status");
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
  if (s.fav_only && s.followed_games.length) parts.push(`好きなカテゴリ ${s.followed_games.length} 件から`);
  else if (s.fav_only) parts.push("好きなカテゴリで検索(まだ無いので全体から)");
  else parts.push("選んだ言語の配信全体から");
  parts.push(`言語: ${s.languages.map((l) => LANG[l] || l).join("・")}`);
  parts.push(`視聴者 ${s.min_viewers}〜${s.max_viewers} 人`);
  if (s.excluded_games.length) parts.push(`除外カテゴリー ${s.excluded_games.length} 件`);
  if (s.include_tags.length) parts.push(`タグ: ${s.include_tags.join("・")} のどれか`);
  if (s.exclude_tags.length) parts.push(`除外タグ ${s.exclude_tags.length} 件`);
  if (status.no_login) parts.push("ログインなし");
  else if (s.hide_followed) parts.push(`フォロー中(${status.followed_count ?? 0})は出さない`);
  if ((!s.fav_only && s.followed_games.length) || s.followed_tags.length) parts.push(`フォロー中: カテゴリ ${s.followed_games.length} 件・タグ ${s.followed_tags.length} 件`);
  $("summary").textContent = parts.join("  ·  ");
  // 「好きなカテゴリで検索」の切り替えと、フォロー中のカテゴリが無いときの注意を実状態に合わせる
  $("favOnly").checked = !!s.fav_only;
  $("autoScan").checked = !!s.auto_scan;
  $("favOnlyWarn").classList.toggle("hidden", !(s.fav_only && s.followed_games.length === 0));
}

// ---------------- 一覧 ----------------

async function loadStreams(reset) {
  if (loading) return;
  loading = true;
  try {
    const want = reset ? Math.max(shown, PAGE) : PAGE;
    const offset = reset ? 0 : shown;
    const query = $("q").value.trim();
    const page = await invoke("get_streams", { sort: $("sort").value, offset, limit: want, query: query || null });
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
    shown += page.items.length;
    $("count").textContent = `${page.total} 件`;
    $("more").classList.toggle("hidden", shown >= page.total);
    const empty = $("empty");
    if (page.total === 0) {
      empty.classList.remove("hidden");
      if (!canFetch(status)) empty.textContent = "";
      else if (query) empty.textContent = `「${query}」を名前・タイトルに含む配信は、今の一覧にありません。`;
      else if (!status.scanning && !status.last_scan_at && !(settings && settings.auto_scan)) empty.textContent = "自動更新はオフです。上の「⟳ 更新」を押すと、配信中の一覧を取得します。";
      else if (status.scanning || !status.last_scan_at) empty.textContent = "配信中の一覧を取得しています…";
      else empty.textContent = "条件に合う配信は今ありません。視聴者数の範囲やタグの条件を見直してみてください。";
    } else empty.classList.add("hidden");
  } catch (e) {
    toast(String(e));
  } finally {
    loading = false;
  }
}

function card(it) {
  const badges = el("div", { class: "badges" });
  if (it.liked) badges.append(el("span", { class: "badge like", text: "♥" }));
  if (it.fav_category) badges.append(el("span", { class: "badge cat", text: "★カテゴリ", title: "フォロー中のカテゴリ・タグの配信" }));
  if (it.is_new) badges.append(el("span", { class: "badge new", text: "NEW", title: "最近初めて見つかった配信者" }));
  if (it.followed) badges.append(el("span", { class: "badge", text: "フォロー中" }));
  if (it.language && it.language !== "ja") badges.append(el("span", { class: "badge lang", text: LANG[it.language] || it.language }));

  const open = () => invoke("open_channel", { userId: it.user_id, login: it.user_login }).catch((e) => toast(String(e)));
  const img = el("img", { loading: "lazy", alt: "", src: it.thumbnail });
  img.addEventListener("error", () => img.remove());
  const thumb = el("div", { class: "thumb", title: "Twitch で開く", onclick: open },
    img,
    badges,
    el("span", { class: "viewers", text: `${it.viewer_count} 人` }),
    el("span", { class: "uptime", text: uptime(it.started_at) }));

  // カードの高さをそろえるため、タグは2段までしか見せない。入りきらない分も読めるよう、全部を title に入れる
  const tags = el("div", { class: "tags", title: it.tags.join(" · ") });
  for (const t of it.tags) {
    tags.append(el("span", { class: "tag" + (isFollowedTag(t) ? " followed" : ""), text: t, onclick: (ev) => tagMenu(ev, t) }));
  }
  const metaBits = [];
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

  return el("div", { class: "card" + (it.liked ? " liked" : "") },
    thumb,
    el("div", { class: "body" },
      el("div", { class: "name", title: `${it.user_name} を Twitch で開く`, onclick: open }, it.user_name + " ",
        it.user_login.toLowerCase() !== it.user_name.toLowerCase() ? el("span", { class: "login", text: it.user_login }) : null),
      el("div", { class: "game" },
        el("span", { class: "gname", text: it.game_name || "カテゴリなし", title: it.game_name || "" }),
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
      $("sort").value === "similar" ? el("div", { class: "meta similar", text: it.similar || "", title: it.similar || "" }) : null,
      el("div", { class: "meta", text: metaBits.join(" · "), title: metaBits.join(" · ") }),
      el("div", { class: "actions" },
        el("div", { class: "actions-row" }, likeB, ngB),
        el("div", { class: "actions-row" }, exB, hB))));
}

async function setMark(it, mark) {
  // カードから押したときは、その配信のジャンルとタグも残す(「♥ と似ている順」の材料)
  await invoke("set_mark", {
    userId: it.user_id, login: it.user_login, name: it.user_name, mark,
    gameId: it.game_id ?? null, gameName: it.game_name ?? null, tags: it.tags ?? null,
  });
  if (mark < 0) {
    toast(`${it.user_name} を非表示にしました`, { label: "設定で確認", onClick: () => openSettingsAt("disliked", it.user_id) });
  } else {
    toast(mark > 0 ? `${it.user_name} を ♥ にしました` : `${it.user_name} の ♥ を外しました`);
  }
  if (!$("settings").classList.contains("hidden")) renderPeople();
}

async function excludeGame(id, name) {
  settings = await invoke("exclude_game", { id, name });
  toast(`カテゴリー「${name}」を除外しました`, { label: "設定で確認", onClick: () => openSettingsAt("exgames", id) });
  renderSettings();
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
  m.style.left = Math.min(ev.clientX, window.innerWidth - 280) + "px";
  m.style.top = Math.min(ev.clientY, window.innerHeight - 130) + "px";
  m.classList.remove("hidden");
}
document.addEventListener("click", () => $("tagmenu").classList.add("hidden"));

function addTag(key, tag) {
  $("tagmenu").classList.add("hidden");
  if (!settings[key].some((t) => t.toLowerCase() === tag.toLowerCase())) settings[key].push(tag);
  const other = key === "include_tags" ? "exclude_tags" : "include_tags";
  settings[other] = settings[other].filter((t) => t.toLowerCase() !== tag.toLowerCase());
  saveNow();
  toast(key === "include_tags" ? `タグ「${tag}」で絞りました` : `タグ「${tag}」を除外しました`);
}

// ---------------- カテゴリ・タグのフォロー ----------------

function toggleFollowGame(game) {
  if (!game || !game.id) return;
  const i = settings.followed_games.findIndex((g) => g.id === game.id);
  if (i >= 0) {
    settings.followed_games.splice(i, 1);
    toast(`「${game.name}」のフォローを外しました`);
  } else {
    settings.followed_games.push({ id: game.id, name: game.name });
    // フォローと除外は両立させない。
    settings.excluded_games = settings.excluded_games.filter((g) => g.id !== game.id);
    toast(`「${game.name}」をフォローしました`);
  }
  saveNow();
}

function toggleFollowTag(tag) {
  const i = settings.followed_tags.findIndex((t) => t.toLowerCase() === tag.toLowerCase());
  if (i >= 0) {
    settings.followed_tags.splice(i, 1);
    toast(`タグ「${tag}」のフォローを外しました`);
  } else {
    settings.followed_tags.push(tag);
    toast(`タグ「${tag}」をフォローしました`);
  }
  saveNow();
}

// カテゴリーの除外の登録・解除。登録すると、そのカテゴリの配信は一覧に出なくなる。
// 保存時の normalize でも行われるが、画面の表示をすぐ合わせるため、フォローからも外す。
function toggleExcludeGame(game) {
  if (!game || !game.id) return;
  const i = settings.excluded_games.findIndex((g) => g.id === game.id);
  if (i >= 0) {
    settings.excluded_games.splice(i, 1);
    toast(`カテゴリー「${game.name}」の除外を外しました`);
  } else {
    settings.excluded_games.push({ id: game.id, name: game.name });
    settings.followed_games = settings.followed_games.filter((g) => g.id !== game.id);
    toast(`カテゴリー「${game.name}」を除外しました(一覧に出しません)`,
      { label: "設定で確認", onClick: () => { $("cats").classList.add("hidden"); openSettingsAt("exgames", game.id); } });
  }
  saveNow();
}


// ---------------- カテゴリ名の入力補助 ----------------

// 入力に合わせて Search Categories の候補を listEl に出し、選ぶと onPick(カテゴリ) を呼ぶ。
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
  input.addEventListener("keydown", (e) => { if (e.key === "Escape") hide(); });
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
      title: "好きなカテゴリに入れます(探すときの近道・優先表示・開始の通知に使います。「好きなカテゴリで検索」をオンにすると、入れたカテゴリの配信だけに絞ります)",
      onclick: () => toggleFollowGame({ id: c.id, name: c.name }),
    }),
    el("button", {
      class: excluded ? "ngb" : "", text: excluded ? "除外中(解除)" : "✕ 除外",
      title: "除外すると、そのカテゴリーの配信を一覧に出しません",
      onclick: () => toggleExcludeGame({ id: c.id, name: c.name }),
    }),
    el("button", { text: "このカテゴリで探す", onclick: () => setBrowse({ game: { id: c.id, name: c.name } }) }));
}

function renderFollowed() {
  const g = settings.followed_games;
  $("followedCats").replaceChildren(...(g.length
    ? g.map((x) => catRow(x))
    : [el("span", { class: "muted", text: "フォロー中のカテゴリはまだありません" })]));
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
        el("button", { text: "解除", onclick: () => toggleExcludeGame(g) })))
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

// ---------------- カテゴリ・タグから探す ----------------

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
  const label = browse.game ? `カテゴリ「${browse.game.name}」` : `タグ「${browse.tag}」`;
  bar.replaceChildren(
    el("span", { text: `${label} の配信を探しています(通常のフィルターと併用しています)` }),
    el("button", { text: "解除", onclick: () => setBrowse(null) }));
  bar.classList.remove("hidden");
}

// ---------------- メイン画面のカテゴリ検索・タグ ----------------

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
      title: "好きなカテゴリに入れます(探すときの近道・優先表示・開始の通知に使います。「好きなカテゴリで検索」をオンにすると、入れたカテゴリの配信だけに絞ります)",
      onclick: () => toggleFollowGame({ id: c.id, name: c.name }),
    }),
    el("button", {
      class: excluded ? "ngb" : "", text: excluded ? "除外中(解除)" : "✕ 除外",
      title: "除外すると、そのカテゴリーの配信を一覧に出しません",
      onclick: () => toggleExcludeGame({ id: c.id, name: c.name }),
    }),
    el("button", { text: "このカテゴリで探す", onclick: () => setBrowse({ game: { id: c.id, name: c.name } }) }));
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
      el("button", { text: "ログアウト", onclick: async () => { await invoke("logout"); } }));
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
  $("liveQuiet").checked = s.live_quiet;
  $("liveSlow").checked = s.live_slow;
  $("liveInterval").value = s.live_interval_min;
  $("favGames").replaceChildren(...(s.followed_games.length
    ? s.followed_games.map((g) => chip(g.name, () => { s.followed_games = s.followed_games.filter((x) => x.id !== g.id); saveNow(); }))
    : [el("span", { class: "muted", text: "まだありません(カテゴリの「☆ フォロー」で入ります)" })]));
  renderExGames();
  $("incTags").replaceChildren(...s.include_tags.map((t) => chip(t, () => { s.include_tags = s.include_tags.filter((x) => x !== t); saveNow(); })));
  $("exTags").replaceChildren(...s.exclude_tags.map((t) => chip(t, () => { s.exclude_tags = s.exclude_tags.filter((x) => x !== t); saveNow(); })));
  renderFindTags();
  renderSummary();
}

// 除外したカテゴリー: 新しく入れた順に、日時と NEW を付けて並べる。「戻す」で除外を外す。
function renderExGames() {
  const s = settings;
  const ex = [...s.excluded_games].sort(byAddedDesc);
  $("exGamesCount").textContent = `(${ex.length} 件)`;
  $("exGames").replaceChildren(...(ex.length
    ? ex.map((g) => el("div", { class: "person", "data-id": g.id },
        el("span", { text: g.name }),
        newMark(g.added_at),
        addedLabel(g.added_at),
        el("button", { text: "戻す", title: "除外をやめて、このカテゴリーの配信を一覧に出します", onclick: () => {
          s.excluded_games = s.excluded_games.filter((x) => x.id !== g.id);
          toast(`カテゴリー「${g.name}」の除外を外しました`);
          saveNow();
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
  s.history_forever = $("keepForever").checked;
  if ($("keepDay").checked) s.history_days = 1;
  else if ($("keepDays").checked) s.history_days = Math.min(3650, Math.max(2, parseInt($("historyDays").value, 10) || 30));
  const themeOn = document.querySelector("[name=theme]:checked");
  if (themeOn) s.theme = themeOn.value;
  s.live_quiet = $("liveQuiet").checked;
  s.live_slow = $("liveSlow").checked;
  s.live_interval_min = parseInt($("liveInterval").value, 10) || 30;
}

async function saveNow() {
  clearTimeout(saveTimer);
  try {
    settings = await invoke("save_settings", { settings });
    renderSettings();
    renderMainCatResults();
    if (!$("cats").classList.contains("hidden")) {
      renderFollowed();
      renderTopCats();
      renderCatFind();
      renderExcludedCats();
    }
    $("saved").textContent = "保存しました";
    setTimeout(() => ($("saved").textContent = ""), 1500);
  } catch (e) {
    toast("保存できませんでした: " + e);
  }
}
function saveSoon() {
  readForm();
  clearTimeout(saveTimer);
  saveTimer = setTimeout(saveNow, 900);
}

for (const id of ["minV", "maxV", "interval", "historyDays", "otherLangs", "liveInterval"]) $(id).addEventListener("input", saveSoon);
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
  const liked = await invoke("list_marked", { mark: 1 });
  const ng = await invoke("list_marked", { mark: -1 });
  const row = (c, label, mark) => el("div", { class: "person", "data-id": c.user_id },
    el("span", { text: c.name + (c.login.toLowerCase() !== c.name.toLowerCase() ? ` (${c.login})` : "") }),
    newMark(c.marked_at),
    addedLabel(c.marked_at),
    el("button", { text: "履歴", onclick: () => openHistory(c.user_id) }),
    el("button", { text: label, onclick: async () => {
      await invoke("set_mark", { userId: c.user_id, login: c.login, name: c.name, mark });
      renderPeople();
    } }));
  $("likedList").replaceChildren(...(liked.length ? liked.map((c) => row(c, "♥ を外す", 0)) : [el("span", { class: "muted", text: "まだいません" })]));
  $("dislikedList").replaceChildren(...(ng.length ? ng.map((c) => row(c, "戻す", 0)) : [el("span", { class: "muted", text: "まだいません" })]));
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
$("testNotify").addEventListener("click", () => { invoke("test_notification"); toast("通知を送りました"); });
$("closeSettings").addEventListener("click", () => {
  if (saveTimer) { readForm(); saveNow(); }
  $("settings").classList.add("hidden");
});

// ---------------- 履歴 ----------------

async function openHistory(userId) {
  const h = await invoke("channel_history", { userId });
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
  t.replaceChildren(el("tr", {}, ...["開始", "長さ(見えていた間)", "最大視聴者", "ジャンル", "タイトル"].map((x) => el("th", { text: x }))));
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
$("refresh").addEventListener("click", () => invoke("scan_now"));
// 自動更新(決まった間隔での取得)のオン・オフ。オフのあいだは「更新」を押したときだけ取得する。
$("autoScan").addEventListener("change", async () => {
  if (!settings) return;
  settings.auto_scan = $("autoScan").checked;
  await saveNow();
  renderStatus();
  toast(settings.auto_scan ? "自動更新をオンにしました(すぐに1回取得します)" : "自動更新をオフにしました。「更新」を押したときだけ取得します");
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
    loadStreams(true);
    // 取得中は何度も届くので、タグ候補は少し間を置いてまとめて取り直す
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
  // 配信時間と「○分前」の表示を1分ごとに更新
  setInterval(() => { if (!document.hidden) { renderStatus(); loadStreams(true); } }, 60000);
})();
