import { defineMessages } from "../define";

/**
 * 法务类长文(隐私政策 / 服务条款 / 代码签名政策)。
 *
 * 每篇文档是 `sections` 数组;`body` 与 `items` 允许内联 HTML(链接、强调、代码),
 * 由 `LegalDoc` 以 `set:html` 渲染——内容均为本文件中的静态字面量,不接受外部输入。
 */
const GH = "https://github.com/zerx-lab/FluxDown";
const ext = (url: string, label: string) =>
  `<a href="${url}" rel="noopener noreferrer" target="_blank">${label}</a>`;
/** 账单 / 退款联系邮箱:服务条款「退款」与「联系我们」两处共用。 */
const BILLING_EMAIL = "1603852@qq.com";
const BILLING_MAIL = `<a href="mailto:${BILLING_EMAIL}">${BILLING_EMAIL}</a>`;

export const legal = defineMessages("legal", {
  en: {
    index: "On this page",
    updated: "Last updated",
    privacy: {
      meta: {
        title: "Privacy Policy - FluxDown",
        description:
          "FluxDown privacy policy. No ads, no tracking, account optional. Your download list stays on your device; this page lists exactly what the apps, the optional FluxDown account and community acceleration send.",
      },
      eyebrow: "Legal · Privacy",
      title: "Privacy <em>Policy</em>",
      updated: "December 29, 2026",
      intro:
        'FluxDown ("we", "our", or "the software") is committed to protecting your privacy. This Privacy Policy explains what information we collect, what we do not collect, and how your data is handled when you use the FluxDown desktop application, the FluxDown mobile apps for iOS and Android, the browser extension, the optional FluxDown account, and this website.',
      sections: [
        {
          id: "collect",
          title: "Information We Collect",
          body: "We collect minimal information necessary to provide and improve our services:",
          items: [
            "<strong>Website analytics:</strong> This website uses Cloudflare Web Analytics (cookieless, aggregated page views) and Google Analytics 4 (page views, referrers and on-page interactions, using first-party cookies). Details are in Website Analytics below.",
            "<strong>Feedback submissions:</strong> When you voluntarily submit feedback through our website, we collect the feedback type, title, description, and optionally your contact information. This data is stored as GitHub Issues in our repository.",
            "<strong>Email subscriptions:</strong> If you subscribe to platform availability notifications, we store your email address in a GitHub Issue. This is used solely to notify you when the requested platform becomes available.",
            "<strong>Anonymous usage counters (desktop and server):</strong> The desktop application and the headless server send two anonymous events: <code>app_installed</code> once and <code>app_active</code> at most once a day. They contain a random installation ID, the operating system, CPU architecture and app version — never URLs, file names or account data. You can turn them off with the Anonymous Usage Statistics switch in settings. The mobile apps do not send these events.",
            "<strong>CDN acceleration network (on by default, desktop and server):</strong> anonymous speed measurements of the download servers' CDN nodes (server host name, node IP address, connection time, speed, whether it worked and which download path it was measured on) and, when you start an HTTPS download, a request for recommended nodes for that host name. Never URLs, file names or account data; see CDN Acceleration Network below. You can turn it off in settings.",
          ],
        },
        {
          id: "account",
          title: "Optional FluxDown Account",
          body: "Every download feature works without an account. If you choose to create or sign in to a FluxDown account, we store the following on our servers to provide account features:",
          items: [
            "<strong>Account details:</strong> your email address, your password (stored only as a salted hash), and the nickname you choose.",
            "<strong>Signed-in devices:</strong> for each device you sign in on, a randomly generated device ID, the device name, platform, app version, and the IP address and time it was last seen, so you can see and manage your devices and keep your account secure.",
            "<strong>Settings sync (optional):</strong> if you turn on sync, the settings groups you select are stored so they can be applied on your other devices. Credentials (feed tokens, cookies, proxies, webhook secrets, plugin passwords) stay on your device unless you separately turn on \"Sync credentials too\" for that collection; they are then stored as plain values with your account until you turn it off, which deletes them from our servers. Download tasks and history are never synced.",
            "<strong>Links you send to your devices:</strong> when you choose to send a download to another of your devices, the link and its options are stored so that device can receive and run it.",
            "<strong>Cloud notifications (opt-in, desktop and server):</strong> if you enable them, task events (file name, size, status, error and queue name) are sent so we can deliver email or Telegram notifications. Download URLs and save folders are only included if you turn on those options separately. Events are kept for 7 days.",
            "<strong>Download route quality:</strong> while signed in, the app reports connection measurements for download servers so FluxDown can choose faster routes. This is the report side of the CDN acceleration network; what it contains, how it is used and how to turn it off is described in the CDN Acceleration Network section below.",
            "<strong>Plans:</strong> if you buy an optional plan on the desktop app or the website, we keep the order record (plan, amount and status) with your account. The mobile apps do not offer purchases.",
            "<strong>Private extension grants and download records:</strong> if an administrator enables a private extension (an extension built for specific customers) for your account, we store the grant (the extension, its validity period and whether it was revoked) and a record of each download of that private extension's package (your account, the extension and version, and the time). Download records are deleted automatically after 365 days, and they do not include your IP address or device information. This data is used only to check that you are entitled to the extension, to safely withdraw a version that turns out to be malicious (the app receives the withdrawal list for extensions you were granted, including after a grant is revoked), and for access auditing. It does not involve your own downloads or download history.",
          ],
        },
        {
          id: "bt-guard",
          title: "BT Leech Protection Evidence Reports",
          body: 'The BT leech protection feature can optionally report evidence about abusive BitTorrent peers to FluxDown so that a shared, signed block list can be built. <strong>It is off by default, and nothing is reported unless you are signed in and have explicitly turned on the evidence reporting switch.</strong> Detection itself runs only on your device. If you turn reporting on, we process:',
          items: [
            "<strong>What is reported:</strong> for each peer that matched a detection rule: the peer's IP address group (a single IPv4 address, or an IPv6 /64 network), the rule that matched, metering figures (bytes delivered to it, redundant bytes, the delivered-to-torrent-size ratio, re-request and rewind counters), the time range it was observed in, and the peer's client fingerprint (the peer ID prefix and client name it announced).",
            "<strong>Torrent identifier:</strong> the torrent's infohash is turned into a one-way keyed hash (HMAC) with a secret key on our server as soon as it arrives. The original infohash is never stored, so the hash cannot be traced back to a torrent.",
            "<strong>What is never reported:</strong> file names, paths and torrent names are not included. Private torrents are never reported. Peers on local, loopback and link-local networks are never reported.",
            "<strong>Purpose:</strong> reports from many signed-in users are compared; only when several independent users report the same address group for several different torrents is it added to a public, signed block list that the apps can download. A single report never lists anyone.",
            "<strong>Retention:</strong> evidence is deleted after a 14-day window. A list entry is taken down automatically 14 days after the last new evidence for it.",
            "<strong>Third-party data:</strong> the block list also contains community data from BTN-Collected-Rules by PBH-BTN, licensed under CC BY 4.0 (" + ext("https://github.com/PBH-BTN/BTN-Collected-Rules", "source") + ").",
            "<strong>If you were listed:</strong> list entries are shown by IP address group only, never with personal data. You can check whether your current IP address is listed, see the reason and the expiry time, and file an appeal on the <a href=\"/bt-guard\">BT leech protection self-check page</a>. Approved appeals are removed and allow-listed.",
          ],
        },
        {
          id: "cdn-network",
          title: "CDN Acceleration Network",
          body: "To pick faster CDN nodes for HTTPS downloads, FluxDown can share anonymous speed measurements and use the ones measured by other users. <strong>It is on by default</strong> and can be turned off at any time (see Your control below). It applies to direct HTTPS downloads only; downloads that go through a proxy or that ignore TLS certificate errors do not take part. When it is on, we process:",
          items: [
            "<strong>What is collected:</strong> the domain name of the download server, the IP address of the CDN node the app actually connected to, the connection time, the transfer speed, whether the transfer succeeded, whether that IP address was found through your system DNS or through a public DNS resolver, and which download path the measurement comes from (the normal direct connection, an extra parallel node, or a node recommended by FluxDown). When measurements are uploaded, our server infers a province / network-operator level region from your network's outgoing IP address and then drops the link to that IP address: only the region group is kept.",
            "<strong>What is not collected:</strong> the full download address (path, parameters and tokens), the file name, the save location and your account identity. A device is identified only by a one-way hash made on our server with a secret salt, used to prevent abuse.",
            "<strong>Who can upload and look up:</strong> uploading measurements requires you to be signed in. Asking for recommended nodes sends the download's domain name to FluxDown (FluxCloud); this also works when you are not signed in.",
            "<strong>What we share:</strong> only in aggregated form. A node is recommended to all users only when enough measurements for it came from several different devices; we never provide individual users' data.",
            "<strong>Retention:</strong> raw measurements are kept for at most 30 days, and an aggregated result is deleted after 30 days without new data. To show how much faster downloads get, we also keep daily totals per domain name (for example how many downloads used extra nodes, the average speed-up, and how many recommended-node lookups were answered) for up to 180 days; these totals contain no device identifiers and no IP addresses.",
            "<strong>Your control:</strong> Settings → Download → Connection → CDN Acceleration Network. It is on by default. Turning it off immediately stops measuring, uploading and asking for recommended nodes, and clears measurements still waiting on your device. It is separate from the experimental multi-CDN switch.",
          ],
        },
        {
          id: "community",
          title: "Community Acceleration",
          body: "When you are signed in and your account is eligible, FluxDown fetches parts of the same public file from other users' devices to speed up a download. It applies automatically as part of your account and stops when you sign out. When it is used, we process:",
          items: [
            "<strong>What is sent to us:</strong> the address, size and version tag (ETag) of public downloads, to find the same file; and a device identifier used by this feature, your network addresses and transferred byte counts, to connect both sides and count contributions. The address is sent whether or not a match is found. We use your IP address to infer your region and network operator. Private addresses, addresses with credentials and downloads through a proxy are never sent.",
            "<strong>Download results:</strong> when a download that used the community ends, the app reports its result to FluxDown's servers (FluxCloud): the download address, file size, file checksum, the bytes that came from the origin server and from the community, the start time, end time and duration, and the outcome of the file check. We use this to find wrong file records and to improve how downloads are scheduled.",
            "<strong>Connection results:</strong> after each attempt to connect to another device, the app reports whether it connected, how it connected, the stage that failed, the network type (NAT) and the time each stage took. Our servers keep only aggregated counts, which are not linked to your account, device or address.",
            "<strong>If community data does not match:</strong> when data from the community differs from the origin server, the app discards the community data and downloads from the origin server instead.",
            "<strong>What other users can see:</strong> your public IP address, that device identifier, the app you use, your network type (NAT) and the file being exchanged; users behind the same public address can also see your local network addresses. The identifier does not change while you keep using the feature, so others can use it to link activity from the same device; it is replaced after 7 days without use. The two devices connect directly.",
            "<strong>Helping others:</strong> off by default; you turn it on from the account page. When on, FluxDown reports and uploads public files you downloaded that are still in the download folder. This uses upload bandwidth and data, and your internet provider may slow your connection. File names come from the download address; local file names and paths are never sent. You can turn it off at any time.",
            "<strong>Upload limits:</strong> you set your upload speed and daily upload amount yourself. FluxCloud does not restrict them and does not raise them for you.",
            "<strong>Retention:</strong> transfer records are kept for 180 days by default. Information about the file itself (address, size, checksum and check outcome) is not linked to your account and is kept longer, so the same file can be found again. After you delete your account, some transfer records remain until the retention period ends, for auditing and abuse handling.",
          ],
        },
        {
          id: "ai-assistant",
          title: "AI Assistant",
          body: "The AI assistant (in the desktop app, the web management interface and on this website) <strong>only sends data when you ask it a question</strong>; if you do not ask, nothing is sent. A conversation you start yourself is content you hand to the assistant to get an answer, not anonymous telemetry. When you ask, we process:",
          items: [
            "<strong>Your question and images:</strong> the text you type, the images you attach (only possible when the current model supports images), the interface language and, from the apps, the app version and platform. They are sent to FluxDown's servers (FluxCloud). Where intent classification is enabled, FluxCloud first sends the question text (not the images) to a classifier we operate and host on Alibaba Cloud Function Compute, which decides whether the question needs the model; the question and images are then forwarded to the third-party AI model provider we have configured to generate the answer.",
            "<strong>Information the assistant reads on your device (desktop app and web management interface only):</strong> to answer questions about your own FluxDown, the assistant can have the app read information locally. The results can include task names, save paths (your home folder is replaced by <code>~</code>), download addresses (credentials removed; for torrents only the tracker's site is kept), settings (sensitive items such as passwords, tokens and keys are masked) and redacted logs, plus version, runtime and network status, installed plugins and components, and diagnostics. This only happens while it is answering a question you asked, and the results are sent to FluxCloud and on to the model provider. The assistant on this website cannot access anything on your device.",
            "<strong>Actions that need your confirmation:</strong> tools that change something (create or manage tasks, change settings) or that connect to an address you specify or to a third party (such as a download route speed test) run only after you approve a confirmation card in the app.",
            "<strong>Conversation history:</strong> your questions, the answers, tool calls and their results, and your thumbs-up/down ratings with optional comments are stored with your account on FluxCloud so you can continue and review them across devices and so we can diagnose problems and improve the assistant. Deleting a conversation (or clearing all of them) hides it from you immediately; the data stays on our servers and is deleted automatically once the retention period (90 days by default) ends. The question text passed to the intent classifier is logged separately, without your account, device or IP address, and is deleted after a retention period (90 days by default) as well.",
            "<strong>Issue reports:</strong> the assistant can draft a bug report or feature request for you. Nothing is submitted until you confirm it (we may review it first); a submitted report is published as a GitHub Issue in our repository and is kept even if you delete the conversation.",
            "<strong>Third parties:</strong> the AI model providers (and, where enabled, external tool services connected by our administrators) that process the content above are chosen and configured by FluxDown and may change; their handling is governed by their own privacy policies. We do not use your questions for advertising and do not sell them.",
          ],
        },
        {
          id: "offline-download",
          title: "Cloud Offline Download",
          body: "Cloud offline download lets FluxDown's servers (FluxCloud) download a link, magnet link or torrent for you and keep the result so you can fetch it to your devices later. <strong>It only runs when you are signed in and create an offline task yourself</strong>; nothing is sent otherwise. It is a service you ask for, not telemetry. When you use it, we process:",
          items: [
            "<strong>What you submit:</strong> the download link, magnet link or torrent file and the optional task name. They are stored with your account so the task can be carried out, shown to you and cleaned up. Your tasks, their sources and their files are only visible to your own account; another account can never list, open, fetch or delete them.",
            "<strong>Request details for HTTP links:</strong> when a link only downloads with your browser session or a login (for example a link captured by the browser extension, or one you created with a cookie, custom request headers or an HTTP username and password), the app sends those details together with the link: cookies, request headers (such as User-Agent and Referer), the HTTP login, and for form downloads the request method and body. If you saved an HTTP login for that site in the app, it is included as well. FluxCloud stores these details encrypted, hands them only to the server that downloads your task, and deletes them as soon as the task finishes, fails or is deleted. They never appear in task lists, logs or the records below, and a task that carries such details is never reused for another user's task nor served from one.",
            "<strong>Downloaded files:</strong> the files are downloaded by servers we rent from our cloud provider (Alibaba Cloud), stored in our cloud storage and delivered to your devices through short-lived signed addresses (about 15 minutes) over our download domains and CDN. Files are kept for the retention period of your plan (7 days if your plan does not set one) and are removed when the task expires or when you delete it. When identical content has already been stored for another task, it is stored only once and your task finishes immediately; the other user never sees your task, your link or your task name.",
            "<strong>Fetching to your device:</strong> the app asks FluxCloud for a download address for each file and downloads it like a normal download. The app remembers which local download belongs to which offline file so that it can request a new address automatically when one expires; this mapping stays on your device.",
            "<strong>Records:</strong> to prevent abuse and to meet legal obligations, we keep a log of offline download events (task created, finished, failed, deleted, download address issued) with your account, the source identifier, the IP address and the device the request came from. This log is kept for 180 days by default and then deleted.",
            "<strong>Content rules:</strong> sources and files can be checked against content rules maintained by our administrators. Content that violates our terms or the law can be blocked, which stops the task and prevents the files from being fetched; administrators can review the records above when investigating abuse.",
            "<strong>Your control:</strong> you can delete an offline task at any time in the app; this cancels it if it is still running and releases its storage. Files you have already fetched to your device are not affected.",
          ],
        },
        {
          id: "not-collect",
          title: "Information We Do NOT Collect",
          body: "FluxDown is designed with a local-first architecture. The FluxDown apps:",
          items: [
            "Do NOT collect or store your download history on any remote server, apart from the records of community acceleration described in the Community Acceleration section above. Download tasks, file paths and progress are stored locally in a SQLite database on your device. Download addresses only leave your device when you send a download to another of your devices, enable the notification options described above, create a cloud offline download task (see the Cloud Offline Download section above), ask the AI assistant a question (see the AI Assistant section above), share a sniffing rule with sample addresses, or use community acceleration or help others with it (see the Community Acceleration section above). The CDN acceleration network sends only the server's domain name and node measurements, never the full address (see the CDN Acceleration Network section above).",
            "Do NOT include advertising, third-party trackers, or crash reporting.",
            "Do NOT require an account, login, or registration to download files.",
            "Do NOT sell or share your personal data with third parties for advertising or tracking.",
          ],
        },
        {
          id: "mobile",
          title: "Mobile Apps",
          body: "The FluxDown apps for iOS and Android run the same download engine locally on your device:",
          items: [
            "Downloaded files and task records stay in the app's storage on your device until you delete them.",
            "Local network access is used only to discover and connect to FluxDown hosts (your computer, NAS or server) that you add or pair with. Connections to your own hosts go directly to them, not through our servers.",
            "Face ID / Touch ID is used only on the device to protect access keys; biometric data never leaves your device and is never available to us.",
            "Notifications about finished or failed downloads are generated locally on your device.",
          ],
        },
        {
          id: "extension",
          title: "Browser Extension",
          body: "The FluxDown browser extension communicates exclusively with the FluxDown desktop application via a local HTTP endpoint (<code>localhost:19527</code>). Specifically:",
          items: [
            "All data transfer between the browser extension and the desktop application occurs locally on your machine. Apart from the rule sharing described below, no data is sent to any external server.",
            "The extension stores your preferences (auto-intercept toggle, file type filters, domain rules) in your browser's local storage (<code>chrome.storage.sync/local</code>). This data syncs only through your browser's built-in sync mechanism, if enabled.",
            "The extension does not access, read, or modify any web page content beyond intercepting download requests.",
            "Sharing a sniffing rule is the only case in which data leaves your device because of the extension, and it happens only when you explicitly choose \"Share to community\" on a local rule. The extension then hands the rule, the title and description you entered, your sample URLs, and the tester cases and page URL you attached to the desktop application, which sends them to FluxCloud together with your signed-in FluxDown account so that the rule can be reviewed and, once approved, published in the community rule pack. Nothing is sent unless you share, and you can withdraw a share at any time from My Shares.",
          ],
        },
        {
          id: "analytics",
          title: "Website Analytics",
          body: `This website uses two analytics services to understand how visitors find and use it. ${ext("https://www.cloudflare.com/web-analytics/", "Cloudflare Web Analytics")} counts aggregated page views without cookies. ${ext("https://policies.google.com/privacy", "Google Analytics 4")} records page views, referrers, approximate location, device and browser type, and on-page interactions such as scrolls and outbound clicks; it sets first-party cookies (<code>_ga</code>, <code>_ga_*</code>) to distinguish visits. Google Analytics 4 does not log or store full IP addresses. Analytics runs only on this website — never in the FluxDown apps or the browser extension — and never sees what you download. You can block it with any content blocker or the ${ext("https://tools.google.com/dlpage/gaoptout", "Google Analytics opt-out add-on")}.`,
          items: [],
        },
        {
          id: "storage",
          title: "Data Storage & Security",
          body: "Your download list (task records, file paths, progress) is stored locally on your device in a SQLite database managed by the FluxDown application. We have no access to that database. When a download uses community acceleration, or you help others with it, the information described in the Community Acceleration section is also sent to our servers. Account data is stored on our own servers and transmitted over HTTPS. Website feedback and subscription data is stored in GitHub Issues within our repository, subject to GitHub's privacy policy.",
          items: [],
        },
        {
          id: "deletion",
          title: "Your Choices & Account Deletion",
          body: "You stay in control of the data described above:",
          items: [
            "Sign out at any time, or remove individual devices from your account, in the app's account settings.",
            "Turn settings sync, cloud notifications, the anonymous usage counters and the CDN acceleration network on or off in settings.",
            "Delete a single AI assistant conversation, or clear all of them, at any time, and choose not to ask the assistant anything; see the AI Assistant section above for how long data is kept.",
            'Delete your FluxDown account at any time in the app: Settings → Account → Delete Account (confirmed with your password or an email code). This permanently removes your account, signed-in devices, synced settings, sent links, notification settings and private extension grants, and deletes your private extension download records. Administrators\' operation logs of granting and revoking access are kept for security auditing but are no longer linked to your account. Order records are kept only where we are legally required to. Files you downloaded stay on your device. If you cannot access the app, contact us through the <a href="{feedback}">Feedback page</a> from your account email.',
          ],
        },
        {
          id: "third-party",
          title: "Third-Party Services",
          body: "Our website interacts with the following third-party services:",
          items: [
            "<strong>GitHub API:</strong> Used server-side to fetch release information and process feedback submissions. Your IP address is not forwarded to GitHub.",
            "<strong>Fonts:</strong> All web fonts are self-hosted on this website. No font requests are made to Google Fonts or any other third-party font service.",
            "<strong>AI model providers:</strong> Only when you ask the AI assistant a question, its content is forwarded through FluxDown's servers to the third-party AI model providers we have configured, to generate the answer. See the AI Assistant section above.",
            "<strong>Alibaba Cloud (Function Compute):</strong> Where intent classification is enabled, the intent classifier we operate runs as a function on Alibaba Cloud Function Compute. Only when you ask the AI assistant a question, the text of your question (without images, account, device or IP information) is sent to that function to be classified, and the result is returned to FluxDown's servers. See the AI Assistant section above.",
          ],
        },
        {
          id: "children",
          title: "Children's Privacy",
          body: "FluxDown does not knowingly collect any personal information from children under the age of 13. Downloading files does not require an account, and the optional account only stores the data described above. If you believe a child under 13 has created an account, contact us and we will delete it.",
          items: [],
        },
        {
          id: "changes",
          title: "Changes to This Policy",
          body: "We may update this Privacy Policy from time to time. Changes will be posted on this page with an updated revision date. We encourage you to review this page periodically.",
          items: [],
        },
        {
          id: "contact",
          title: "Contact Us",
          body: 'If you have any questions about this Privacy Policy, please reach out to us through the <a href="{feedback}">Feedback page</a> on our website.',
          items: [],
        },
        {
          id: "partnerLinks",
          title: "Partner Link Attribution",
          body: "Some partner sites link to us through a fixed address of the form <code>fluxdown.com/go/&lt;partner&gt;</code>. Opening it stores a first-party cookie <code>fd_src</code> (the partner's short name only, 30 days, HttpOnly) in your browser, which lets us attribute a later download click or account sign-up on this website to that partner. We keep only daily aggregate counts per partner (visits, downloads, sign-ups). To count distinct visitors we store a salted one-way hash of your IP address and the day, deleted within 2 days; we never store your raw IP address for this purpose. The statistics are not linked to what you download, to your account profile, or to the FluxDown apps — installs and app usage are never attributed. Delete the cookie in your browser at any time to stop attribution.",
          items: [],
        },
      ],
    },
    terms: {
      meta: {
        title: "Terms of Service - FluxDown",
        description:
          "FluxDown terms of service: license, acceptable use, paid cloud plans, pricing, refunds, warranties and liability for the FluxDown apps, browser extension, FluxCloud and website.",
      },
      eyebrow: "Legal · Terms",
      title: "Terms of <em>Service</em>",
      updated: "December 29, 2026",
      intro:
        'Please read these Terms of Service ("Terms") carefully before using FluxDown software, browser extension, FluxCloud cloud services, and website (collectively, the "Service"). By using the Service, you agree to be bound by these Terms.',
      sections: [
        {
          id: "acceptance",
          title: "Acceptance of Terms",
          body: "By downloading, installing, or using FluxDown, you agree to these Terms. If you do not agree, please do not use the Service. We reserve the right to update these Terms at any time, and continued use constitutes acceptance of any changes.",
          items: [],
        },
        {
          id: "license",
          title: "License",
          body: "FluxDown is provided as free software. Subject to these Terms, we grant you a non-exclusive, non-transferable, revocable license to use the software for personal or commercial purposes. You may:",
          items: [
            "Download, install, and use FluxDown on any number of devices you own or control.",
            "Use the browser extension alongside the desktop application.",
            "Share the official download link with others.",
          ],
        },
        {
          id: "acceptable-use",
          title: "Acceptable Use",
          body: "You agree to use FluxDown only for lawful purposes. You must NOT use the Service to:",
          items: [
            "Download content that infringes upon the intellectual property rights of others, including copyrighted material without authorization.",
            "Violate any applicable local, national, or international laws or regulations.",
            "Attempt to reverse-engineer, decompile, or disassemble the software, except as permitted by applicable law.",
            "Distribute modified versions of the software under the FluxDown name without explicit permission.",
          ],
        },
        {
          id: "community",
          title: "Community Acceleration",
          body: "When you are signed in and your account is eligible, FluxDown fetches parts of the same public file from other users' devices to speed up a download. It applies automatically as part of your account and stops when you sign out. By using it you accept the following:",
          items: [
            "<strong>Data sent to FluxDown:</strong> the address, size and version tag of public downloads, a device identifier used by this feature, your network addresses and transferred byte counts. When a download that used the community ends, the app also reports its result: the download address, file size, file checksum, bytes from the origin server and from the community, start time, end time and duration, and the outcome of the file check, which we use to find wrong file records and to improve scheduling. After each attempt to connect to another device it reports whether and how it connected, the stage that failed, the network type (NAT) and the time each stage took; only aggregated counts are kept, not linked to your account, device or address.",
            "<strong>Visible to other users:</strong> your public IP address, that device identifier, the app you use, your network type (NAT) and the file being exchanged; users behind the same public address can also see your local network addresses. The two devices connect directly.",
            "<strong>Mismatched data:</strong> when data from the community differs from the origin server, the app discards it and downloads from the origin server instead.",
            "<strong>Helping others:</strong> off by default; you turn it on from the account page and can turn it off at any time. When on, FluxDown reports and uploads public files you downloaded that are still in the download folder, which uses upload bandwidth and data and may lead your internet provider to slow your connection.",
            "<strong>Upload limits:</strong> you set your upload speed and daily upload amount yourself. FluxCloud does not restrict them and does not raise them for you.",
            'How this data is handled and how long it is kept is described in the <a href="{privacy}#community">Privacy Policy</a>.',
          ],
        },
        {
          id: "ip",
          title: "Intellectual Property",
          body: "The FluxDown name, logo, and associated branding are the intellectual property of the FluxDown project. The software's source code is subject to its respective license terms. All content on this website, including text, graphics, and design, is owned by FluxDown unless otherwise noted.",
          items: [],
        },
        {
          id: "warranties",
          title: "Disclaimer of Warranties",
          body: 'FluxDown is provided "AS IS" and "AS AVAILABLE" without warranties of any kind, either express or implied, including but not limited to implied warranties of merchantability, fitness for a particular purpose, and non-infringement. We do not warrant that the Service will be uninterrupted, error-free, or free of harmful components.',
          items: [],
        },
        {
          id: "liability",
          title: "Limitation of Liability",
          body: "To the maximum extent permitted by applicable law, FluxDown and its contributors shall not be liable for any indirect, incidental, special, consequential, or punitive damages, or any loss of profits or revenues, whether incurred directly or indirectly, or any loss of data, use, goodwill, or other intangible losses resulting from your use of the Service.",
          items: [],
        },
        {
          id: "feedback",
          title: "User Content & Feedback",
          body: "When you submit feedback, bug reports, or feature requests through our website, you grant us a non-exclusive, worldwide, royalty-free license to use, reproduce, and display such content for the purpose of improving FluxDown. We will not share your contact information with third parties.",
          items: [],
        },
        {
          id: "termination",
          title: "Termination",
          body: "You may stop using FluxDown at any time by uninstalling the software and removing the browser extension. We reserve the right to modify or discontinue the Service at any time without prior notice. Upon termination, all provisions of these Terms that by their nature should survive will remain in effect.",
          items: [],
        },
        {
          id: "plans",
          title: "Paid Plans, Pricing & Billing",
          body: 'The FluxDown apps, browser extension and every local download feature are free. Only FluxCloud cloud services are sold, in the two forms below. Current plans, prices and term lengths are listed on the <a href="{pricing}">Pricing page</a>; the amount shown at checkout before you pay is the final amount charged.',
          items: [
            "<strong>Permanent plans (one-time purchase).</strong> Paid once, in a single payment. There is no recurring fee, no billing period and nothing to renew; the plan's entitlements stay on your account for as long as the FluxCloud service operates.",
            "<strong>Membership cards (fixed term).</strong> Paid once per term; each card's term length in days is shown on the Pricing page. Cards are renewed manually: they never auto-renew and are never charged automatically. Renewing the same card extends it from its current end date. When a card expires you automatically return to your permanent plan's entitlements, or to the free plan if you have none.",
            "<strong>No automatic charges.</strong> We do not sell subscriptions and have no auto-renewal. You are only ever charged for a purchase you start yourself.",
            "<strong>Payment methods and currency.</strong> WeChat Pay is settled in CNY. International cards, Apple Pay and Google Pay are processed by our payment provider Waffo and charged in USD. USDT is paid on the networks listed at checkout. Card details are handled by the payment provider and are never stored by FluxDown.",
            "<strong>Upgrades and promotions.</strong> When upgrading, the amount already paid for your current plan may be credited, as shown at checkout. Promotional prices and referral discounts apply only where checkout shows them.",
            "<strong>Price changes.</strong> We may change prices for future purchases. Completed orders are never repriced or charged again.",
            "For plans marked as entitlement-locked, published entitlements can only be increased, never reduced; the plan page states whether a plan is locked.",
            "Plans are for your own use. Reselling, sharing accounts or abuse (including bulk automated downloading) may result in restricted or revoked entitlements.",
          ],
        },
        {
          id: "refunds",
          title: "Refunds & Cancellation",
          body: "Plans and cards are digital services activated as soon as payment is confirmed. The following rules apply equally to permanent plans and membership cards (including renewals):",
          items: [
            "<strong>7-day refund.</strong> You may request a full refund of any order within 7 days of payment, for any reason. The refund is the amount actually paid for that order, and the plan or card granted by that order is revoked once the refund is issued.",
            "<strong>After 7 days.</strong> Orders are non-refundable after 7 days from payment, including membership card time that has not been used yet.",
            "<strong>Always refunded.</strong> Duplicate charges, and payments whose plan we cannot activate, are refunded in full at any time.",
            "<strong>Statutory rights.</strong> Nothing in these Terms limits any refund or withdrawal right you have under applicable law.",
            "<strong>Not eligible.</strong> Orders on accounts restricted for violating these Terms are not eligible for the 7-day refund.",
            "<strong>Cancellation.</strong> Nothing renews automatically, so there is no subscription to cancel: a membership card simply ends on its expiry date, and you are never charged again unless you buy again. To cancel an order within 7 days, request a refund as described below.",
            `<strong>How to request.</strong> Email ${BILLING_MAIL} from your account email with your order number and the reason. We usually reply within 3 business days. Approved refunds go back to the original payment method (for USDT, to an address on the same network that you provide) and typically arrive within 5–10 business days, depending on the payment channel.`,
            "<strong>Billing disputes.</strong> If you think a charge is wrong, please contact us before disputing it with your bank or card issuer. A refunded or charged-back order has its plan revoked.",
          ],
        },
        {
          id: "changes",
          title: "Changes to These Terms",
          body: "We reserve the right to modify these Terms at any time. Updated Terms will be posted on this page with a revised date. Your continued use of the Service after any changes indicates your acceptance of the new Terms. Changes never apply retroactively to orders already completed.",
          items: [],
        },
        {
          id: "contact",
          title: "Contact Us",
          body: `For billing and refunds, email ${BILLING_MAIL}. For any other questions about these Terms of Service, reach out to us through the <a href="{feedback}">Feedback page</a> on our website.`,
          items: [],
        },
      ],
    },
    signing: {
      meta: {
        title: "Code Signing Policy - FluxDown",
        description:
          "FluxDown code signing policy. Free code signing provided by SignPath.io, certificate by SignPath Foundation.",
      },
      eyebrow: "Trust · Code signing",
      title: "Code Signing <em>Policy</em>",
      updated: "July 10, 2026",
      intro: `This project signs and distributes release artifacts. Free code signing provided by ${ext("https://about.signpath.io", "SignPath.io")}, certificate by ${ext("https://signpath.org", "SignPath Foundation")}.`,
      pipeline: {
        caption: "signing pipeline · windows",
        steps: [
          { k: "source", v: "zerx-lab/FluxDown" },
          { k: "build", v: "GitHub Actions CI" },
          { k: "approve", v: "Maintainer, manual" },
          { k: "sign", v: "SignPath · HSM key" },
          { k: "publish", v: "GitHub Releases" },
        ],
      },
      sections: [
        {
          id: "what",
          title: "What is signed",
          body: "",
          items: [
            `Windows installer packages and executables (<code>.exe</code>, <code>.msi</code>) published on ${ext(`${GH}/releases`, "GitHub Releases")}.`,
          ],
        },
        {
          id: "process",
          title: "Build and signing process",
          body: "",
          items: [
            `All artifacts are built from the public repository ${ext(GH, "zerx-lab/FluxDown")} using GitHub Actions CI.`,
            "Only CI-built artifacts are submitted to SignPath for signing.",
            "The private key is held by SignPath on HSM. This project does not store or have access to the private key.",
            "Every signing request requires explicit manual approval by the maintainer.",
          ],
        },
        {
          id: "roles",
          title: "Team roles",
          body: "",
          items: [
            `<strong>Authors</strong> (commit access, can modify the repository without additional reviews): ${ext("https://github.com/zerx-lab", "zerx-lab")}`,
            `<strong>Reviewers</strong> (all external pull requests are reviewed before merge): ${ext("https://github.com/zerx-lab", "zerx-lab")}`,
            `<strong>Approvers</strong> (each signing request requires explicit approval): ${ext("https://github.com/zerx-lab", "zerx-lab")}`,
          ],
        },
        {
          id: "platforms",
          title: "Other platforms",
          body: "",
          items: [
            "macOS: the app and DMG are signed with an Apple Developer ID (Hardened Runtime) and notarized by Apple; the notarization ticket is stapled, so Gatekeeper verifies them even offline.",
            "Linux: artifacts (AppImage / deb / Arch / portable) are currently not cryptographically signed; obtain them only from the official GitHub Releases page.",
          ],
        },
        {
          id: "privacy",
          title: "Privacy policy",
          body: 'FluxDown does not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it (e.g. checking for updates on GitHub Releases). See the full <a href="{privacy}">Privacy Policy</a>.',
          items: [],
        },
      ],
    },
  },
  zh: {
    index: "本页目录",
    updated: "最后更新",
    privacy: {
      meta: {
        title: "隐私政策 - FluxDown",
        description: "FluxDown 隐私政策。无广告、无追踪，账户可选。下载列表保存在你的设备本地；本页逐项列出各应用、可选的 FluxDown 账户与社区加速会发送哪些数据。",
      },
      eyebrow: "法律 · 隐私",
      title: "隐私<em>政策</em>",
      updated: "2026 年 12 月 29 日",
      intro:
        "FluxDown（以下简称「我们」或「本软件」）致力于保护您的隐私。本隐私政策说明了当您使用 FluxDown 桌面应用、iOS 与 Android 移动应用、浏览器扩展、可选的 FluxDown 账户和本网站时，我们收集哪些信息、不收集哪些信息以及如何处理您的数据。",
      sections: [
        {
          id: "collect",
          title: "我们收集的信息",
          body: "我们仅收集提供和改进服务所必需的最少信息：",
          items: [
            "<strong>网站分析：</strong>本网站使用 Cloudflare Web Analytics（不使用 Cookie，仅聚合页面浏览量）与 Google Analytics 4（页面浏览、来源与页内互动，使用第一方 Cookie），详见下文「网站分析」。",
            "<strong>反馈提交：</strong>当您通过网站自愿提交反馈时，我们收集反馈类型、标题、描述以及可选的联系方式。这些数据以 GitHub Issue 的形式存储在我们的代码仓库中。",
            "<strong>邮件订阅：</strong>如果您订阅了平台可用性通知，我们会将您的邮箱地址存储在 GitHub Issue 中，仅用于在所请求的平台可用时通知您。",
            "<strong>匿名使用计数（桌面端与服务器端）：</strong>桌面应用与无界面服务器会发送两个匿名事件：安装时一次 <code>app_installed</code>，每天至多一次 <code>app_active</code>。其中只包含随机安装 ID、操作系统、CPU 架构和应用版本，绝不包含链接、文件名或账户信息，可在设置中通过「匿名使用统计」开关关闭。移动应用不发送这些事件。",
            "<strong>CDN 加速网络（默认开启，桌面端与服务器端）：</strong>下载服务器 CDN 节点的匿名测速数据（服务器域名、节点 IP、连接耗时、速度、是否成功以及测速所在的下载路径），以及开始 HTTPS 下载时对该域名推荐节点的查询。绝不包含链接、文件名或账户信息，详见下文「CDN 加速网络」，可在设置中关闭。",
          ],
        },
        {
          id: "account",
          title: "可选的 FluxDown 账户",
          body: "不登录账户也能使用全部下载功能。如果您选择注册或登录 FluxDown 账户，我们会在服务器上保存以下数据以提供账户功能：",
          items: [
            "<strong>账户资料：</strong>您的邮箱地址、密码（仅以加盐哈希形式保存）以及您设置的昵称。",
            "<strong>已登录设备：</strong>每台登录设备的随机设备 ID、设备名称、平台、应用版本，以及最近一次在线的 IP 地址与时间，用于让您查看和管理设备并保障账户安全。",
            "<strong>设置同步（可选）：</strong>开启同步后，保存您所选的设置分组，以便应用到您的其他设备。凭据（订阅令牌、Cookie、代理、Webhook 密钥、插件密码）默认只留在本设备；仅当您对某个集合单独开启「同时同步凭据」时才随账号以明文保存，关闭后即从服务器删除。下载任务与历史永不同步。",
            "<strong>发送到您设备的链接：</strong>当您选择把下载发送到自己的另一台设备时，会保存该链接及其选项，以便那台设备接收并执行。",
            "<strong>云端推送（需主动开启，桌面端与服务器端）：</strong>开启后会发送任务事件（文件名、大小、状态、错误与队列名），用于投递邮件或 Telegram 通知。下载地址与保存目录只有在您分别开启对应选项时才会包含。事件保留 7 天。",
            "<strong>下载线路质量：</strong>登录期间，应用会上报下载服务器的连接测量数据，用于为 FluxDown 选择更快的线路。这是 CDN 加速网络的上报部分；具体内容、用途与关闭方法见下文「CDN 加速网络」一节。",
            "<strong>套餐：</strong>如果您在桌面应用或网站上购买可选套餐，我们会在账户中保存订单记录（套餐、金额与状态）。移动应用不提供任何购买。",
            "<strong>私有扩展授权与下载记录：</strong>如果管理员为您的账户开通了某个私有扩展（面向特定客户定制的扩展），我们会保存授权记录（扩展、有效期、是否已撤销），以及每次下载该私有扩展安装包的记录（您的账户、扩展与版本、下载时间）。下载记录保留 365 天后自动删除；这些记录不包含您的 IP 地址或设备信息。这些数据只用于三件事：校验您是否有权获取该扩展；在某个版本被判定为恶意时安全撤回（应用会收到您曾获授权的扩展的撤回清单，授权被撤销后同样如此）；以及访问审计。该功能不涉及您自己的下载内容或下载历史。",
          ],
        },
        {
          id: "bt-guard",
          title: "BT 防吸血证据上报",
          body: 'BT 防吸血功能可以选择性地把恶意 BitTorrent 对端的证据上报给 FluxDown，用于生成共享的签名黑名单。<strong>该功能默认关闭；只有您已登录并明确开启「证据上报」开关后才会上报任何内容。</strong>检测本身只在您的设备上运行。开启上报后，我们会处理：',
          items: [
            "<strong>上报内容：</strong>对每个命中检测规则的对端：其 IP 地址组（单个 IPv4 地址，或 IPv6 /64 网络）、命中的规则、计量数据（向其送达的字节数、重复字节数、送达量与种子体积之比、重复请求与回退计数）、观察到的时间段，以及对端的客户端特征（其声明的 peer ID 前缀与客户端名称）。",
            "<strong>种子标识：</strong>种子的 infohash 在到达我们服务器时立即用服务端密钥做单向散列（HMAC），不保存原值，散列值无法反推出具体种子。",
            "<strong>绝不上报的内容：</strong>不包含文件名、路径与种子名；私有种子永不上报；局域网、回环与链路本地地址的对端永不上报。",
            "<strong>用途：</strong>我们对多位已登录用户的上报做交叉比对；只有多个独立用户针对多个不同种子上报同一地址组时，才会把它加入应用可下载的公开签名名单。单次上报不会使任何人被列入。",
            "<strong>保存期限：</strong>证据在 14 天窗口后删除；名单条目在最近一次新证据后 14 天无新证据即自动下架。",
            "<strong>第三方数据：</strong>名单还包含来自 PBH-BTN 的 BTN-Collected-Rules 的社区数据，采用 CC BY 4.0 许可（" + ext("https://github.com/PBH-BTN/BTN-Collected-Rules", "来源") + "）。",
            "<strong>如果您被列入名单：</strong>名单条目只以 IP 地址组展示，不含任何个人信息。您可以在 <a href=\"/zh/bt-guard\">BT 防吸血自查页</a> 查询当前 IP 地址是否在名单中、查看原因与到期时间并提出申诉；申诉通过后条目会被移除并加入白名单。",
          ],
        },
        {
          id: "cdn-network",
          title: "CDN 加速网络",
          body: "为了给 HTTPS 下载选择更快的 CDN 节点，FluxDown 可以匿名共享测速数据，并使用其他用户测得的数据。<strong>该功能默认开启</strong>，可随时关闭（见下文「您的控制」）。它只适用于直连的 HTTPS 下载；经过代理或忽略 TLS 证书错误的下载不参与。开启时，我们会处理：",
          items: [
            "<strong>收集的内容：</strong>下载所用的服务器域名、应用实际连接的 CDN 节点 IP、连接耗时、传输速度、是否成功、该 IP 是由系统 DNS 还是公共 DNS 解析得到，以及该测速来自哪条下载路径（常规直连、额外并行节点或 FluxDown 推荐的节点）。上传时，我们的服务器会根据您网络的出口 IP 推断省份 / 运营商级别的地域，随后丢弃与该出口 IP 的关联，只保存地域分组。",
            "<strong>不收集的内容：</strong>完整的下载地址（路径、参数、令牌）、文件名、保存位置与账户身份。设备只以服务器端加盐的单向散列标识，用于防止刷量。",
            "<strong>谁可以上传与查询：</strong>上传测速数据需要登录；查询推荐节点时会把下载所用的域名发送给 FluxDown（FluxCloud），未登录也可使用。",
            "<strong>我们如何共享：</strong>只以聚合形式共享。只有某个节点的足量样本来自多台不同设备时，才会向所有用户推荐；我们不提供任何个体用户的数据。",
            "<strong>保存期限：</strong>原始测速数据最多保留 30 天；聚合结果在 30 天无新数据后删除。为了展示下载实际提速多少，我们还会按域名保存每日汇总（例如使用额外节点的下载数、平均提速倍数、推荐节点查询的应答次数），最多 180 天；这些汇总不含设备标识，也不含 IP 地址。",
            "<strong>您的控制：</strong>设置 → 下载 → 连接 → 「CDN 加速网络」。默认开启；关闭后立即停止测速、上报与推荐节点查询，并清空本机尚未上报的数据。它与实验性的多 CDN 开关相互独立。",
          ],
        },
        {
          id: "community",
          title: "社区加速",
          body: "登录且账号可以使用加速时，FluxDown 会从其他用户的设备取回同一个公开文件的一部分，让下载更快。此功能随账号权益自动生效，退出登录后停止。使用时，我们会处理：",
          items: [
            "<strong>发送给我们的内容：</strong>公开下载的地址、文件大小与版本标识（ETag），用来查找相同的文件；本功能使用的设备标识、本机网络地址与传输字节数，用来连接双方和统计贡献。不论有没有找到相同的文件，地址都会发送。我们会根据您的 IP 地址判断地区和运营商。私有地址、带凭据的地址以及经过代理的下载不会发送。",
            "<strong>下载结果：</strong>用到社区的下载结束后，应用会向 FluxDown 服务器（FluxCloud）上报这次下载的结果：下载地址、文件大小、文件校验值、来自源站与来自社区的字节数、起止时间与用时、核对结果。用途是发现错误的文件记录并改进调度。",
            "<strong>连接结果：</strong>每次尝试连接其他设备后，应用会上报连接是否成功、连接方式、失败的阶段、网络类型（NAT）与各阶段用时。云端只保留汇总计数，不与账号、设备或地址关联。",
            "<strong>数据不一致时：</strong>社区数据与源站不一致时，软件会丢弃社区数据，改从源站下载。",
            "<strong>其他用户能看到的内容：</strong>您的公网 IP 地址、上述设备标识、所用的应用、网络类型（NAT），以及正在交换的文件；与您使用同一公网出口的用户还能看到内网地址。该标识长期不变，对方可以用它把同一台设备的多次活动联系起来；连续 7 天不使用后会更换。连接直接在两台设备之间建立。",
            "<strong>帮助其他用户：</strong>默认关闭，需要您在账户页打开。打开后，FluxDown 会上报并上传您下载过、仍在下载目录里的公开文件，占用上行带宽和流量，家庭宽带可能因此被运营商限速。文件名取自下载地址，不会发送本机文件名或路径。可随时关闭。",
            "<strong>上传限制：</strong>上传速度与每日上传量由您自己设置，FluxCloud 不限制，也不会代您提高。",
            "<strong>保存期限：</strong>传输记录默认保留 180 天。文件本身的信息（地址、大小、校验值与核对结果）不与账号关联，保留时间更长，用于再次找到相同的文件。注销账号后，部分传输记录仍会保留到期满，用于审计和处理滥用。",
          ],
        },
        {
          id: "ai-assistant",
          title: "AI 助手",
          body: "AI 助手（桌面应用、网页管理界面与本网站内的对话）<strong>只在您主动提问时才会发送数据</strong>；不提问就不会发送任何内容。您主动发起的助手对话是您交给助手用来获得回答的内容，不属于匿名遥测。提问时，我们会处理：",
          items: [
            "<strong>您的问题与图片：</strong>您输入的文字、附带的图片（仅当当前模型支持图片时可附）、界面语言，以及应用端的应用版本与平台。这些内容发送到 FluxDown 服务器（FluxCloud）。启用意图分类时，FluxCloud 会先把问题文字（不含图片）发送到我们运营、部署在阿里云函数计算上的分类器，由它判断问题是否需要交给大模型；随后问题与图片转交给我们配置的第三方 AI 模型服务商生成回答。",
            "<strong>助手在您设备上读取的信息（仅桌面应用与网页管理界面）：</strong>为回答关于您自己 FluxDown 的问题，助手可以让应用在本机读取信息。结果可能包含任务名、保存路径（主目录以 <code>~</code> 代替）、下载地址（已去除凭据；BT 的 tracker 只保留站点）、设置（密码、令牌、密钥等敏感项已遮蔽）与经过脱敏的日志，以及版本、运行状态、网络状态、已安装的插件 / 组件与诊断结果。这些读取只发生在回答您提出的问题期间，结果会发送到 FluxCloud 并转交给模型服务商。本网站上的助手无法访问您设备上的任何内容。",
            "<strong>需要您确认的操作：</strong>会修改内容的工具（新建或管理任务、修改设置）以及会连接您指定的地址或第三方的工具（例如下载线路测速），只有在您于应用内批准确认卡片后才会执行。",
            "<strong>对话记录：</strong>您的提问、回答、工具调用及其结果，以及您的点赞 / 点踩与可选的说明，会随账户保存在 FluxCloud，方便您跨设备继续和回看，也用于排查问题与改进助手。删除对话（或清空全部）后，对话会立即对您隐藏；数据仍保留在我们的服务器上，保留期（默认 90 天）届满后自动清理。传给意图分类器的问题原文会单独记录（不含账户、设备与 IP 地址），同样在保留期（默认 90 天）届满后清理。",
            "<strong>问题单：</strong>助手可以替您起草缺陷报告或功能建议。您确认之前不会提交（提交前我们可能先审核）；已提交的问题单会作为 GitHub Issue 发布在我们的仓库中，即使您删除了对话也会保留。",
            "<strong>第三方：</strong>处理上述内容的 AI 模型服务商（以及管理员接入的外部工具服务，如已启用）由 FluxDown 选择与配置，可能调整，其处理方式受各自隐私政策约束。我们不会把您的提问用于广告，也不会出售。",
          ],
        },
        {
          id: "offline-download",
          title: "云端离线下载",
          body: "云端离线下载由 FluxDown 服务器（FluxCloud）替您下载链接、磁力链接或种子，并保存结果，方便您稍后取回到自己的设备。<strong>只有在您登录后亲自创建离线任务时才会运行</strong>，否则不会发送任何内容。这是您主动使用的服务，不属于遥测。使用时，我们会处理：",
          items: [
            "<strong>您提交的内容：</strong>下载链接、磁力链接或种子文件，以及可选的任务名称。这些内容随您的账户保存，用于执行任务、向您展示进度和到期清理。您的任务、来源与文件只对您自己的账户可见，其他账户无法列出、查看、取回或删除。",
            "<strong>HTTP 链接的请求信息：</strong>链接需要您的浏览器会话或登录才能下载时（例如浏览器扩展捕获的链接，或您新建时填写了 Cookie、自定义请求头、HTTP 用户名和密码的链接），应用会把这些信息随链接一起发送：Cookie、请求头（如 User-Agent、Referer）、HTTP 登录信息，表单下载还包括请求方法与请求体。若您在应用中为该站点保存过 HTTP 登录信息，也会一并发送。FluxCloud 加密保存这些信息，只交给替您下载该任务的服务器，任务完成、失败或被删除后立即删除。它们不会出现在任务列表、日志与下文的记录中；带有这些信息的任务既不会被其他用户的任务复用，也不会复用其他用户的任务。",
            "<strong>下载的文件：</strong>文件由我们向云服务商（阿里云）租用的服务器下载，存放在我们的云存储中，并通过短期签名地址（约 15 分钟有效）经我们的下载域名与 CDN 交付到您的设备。文件按您套餐的保留期保存（套餐未设置时为 7 天），任务到期或被您删除后清理。若相同内容已为其他任务保存过，只保存一份，您的任务会立即完成；其他用户看不到您的任务、链接或任务名称。",
            "<strong>取回到设备：</strong>应用为每个文件向 FluxCloud 申请下载地址，再像普通下载一样下载。应用会记住哪个本机下载对应哪个离线文件，以便地址过期时自动申请新地址；这份对应关系只保存在您的设备上。",
            "<strong>记录：</strong>为防止滥用并履行法律义务，我们会记录离线下载事件（创建、完成、失败、删除任务，签发下载地址），包含您的账户、来源标识、发起请求的 IP 地址与设备。该记录默认保留 180 天后删除。",
            "<strong>内容规则：</strong>来源与文件可能会按管理员维护的内容规则检查。违反服务条款或法律的内容可能被屏蔽，任务随之停止且文件无法取回；调查滥用时管理员可以查阅上述记录。",
            "<strong>您的控制：</strong>您可以随时在应用中删除离线任务；仍在进行的任务会被取消，并释放其占用的存储。已取回到设备上的文件不受影响。",
          ],
        },
        {
          id: "not-collect",
          title: "我们不收集的信息",
          body: "FluxDown 采用本地优先架构设计。FluxDown 各应用：",
          items: [
            "除上文「社区加速」一节所述的社区加速记录外，不会在任何远程服务器上收集或保存您的下载历史。下载任务、文件路径与进度均存储在您设备上的本地 SQLite 数据库中。只有当您主动把链接发送到自己的其他设备、开启上文所述的推送选项、创建云端离线下载任务（见上文「云端离线下载」一节）、主动向 AI 助手提问（见上文「AI 助手」一节）、分享带样例地址的嗅探规则，或使用社区加速、帮助其他用户（见上文「社区加速」一节）时，下载地址才会离开您的设备。CDN 加速网络只发送服务器域名与节点测速数据，绝不发送完整链接（见上文「CDN 加速网络」一节）。",
            "不包含广告、第三方追踪器或崩溃报告。",
            "下载文件不需要任何形式的账户、登录或注册。",
            "不会出于广告或追踪目的向第三方出售或共享您的个人数据。",
          ],
        },
        {
          id: "mobile",
          title: "移动应用",
          body: "FluxDown 的 iOS 与 Android 应用在您的设备本地运行同一套下载引擎：",
          items: [
            "下载的文件与任务记录保存在您设备上的应用存储中，直到您将其删除。",
            "本地网络权限仅用于发现并连接您添加或配对的 FluxDown 主机（您的电脑、NAS 或服务器）。与您自己主机的连接直接建立，不经过我们的服务器。",
            "面容 ID / 触控 ID 仅在设备本地用于保护访问密钥；生物识别数据不会离开您的设备，我们也无法获取。",
            "下载完成或失败的通知均由您的设备在本地生成。",
          ],
        },
        {
          id: "extension",
          title: "浏览器扩展",
          body: "FluxDown 浏览器扩展仅通过本地 HTTP 端点（<code>localhost:19527</code>）与 FluxDown 桌面应用通信。具体而言：",
          items: [
            "浏览器扩展与桌面应用之间的所有数据传输都在您的设备本地进行。除下文所述的规则分享外，不会向任何外部服务器发送数据。",
            "扩展将您的偏好设置（自动拦截开关、文件类型过滤器、域名规则）存储在浏览器的本地存储中（<code>chrome.storage.sync/local</code>）。这些数据仅通过浏览器自带的同步机制进行同步（如已启用）。",
            "扩展不会访问、读取或修改任何网页内容，仅拦截下载请求。",
            "分享嗅探规则是扩展唯一会让数据离开您设备的情形，且仅在您对某条本地规则明确点击「分享到社区」时发生。此时扩展会把规则、您填写的标题和说明、样例地址，以及您附带的测试用例和页面地址交给桌面应用，由桌面应用连同您已登录的 FluxDown 账户一并发送到 FluxCloud，用于审核，并在通过后发布到社区规则包。未分享时不会发送任何内容，您可随时在「我的分享」中撤回。",
          ],
        },
        {
          id: "analytics",
          title: "网站分析",
          body: `本网站使用两项分析服务来了解访客如何找到并使用本站。${ext("https://www.cloudflare.com/web-analytics/", "Cloudflare Web Analytics")} 不使用 Cookie，只统计聚合的页面浏览量。${ext("https://policies.google.com/privacy", "Google Analytics 4")} 记录页面浏览、来源、大致地区、设备与浏览器类型以及滚动、外链点击等页内互动，并设置第一方 Cookie（<code>_ga</code>、<code>_ga_*</code>）以区分访问；Google Analytics 4 不记录也不存储完整 IP 地址。分析只在本网站运行，FluxDown 应用与浏览器扩展中都没有，也绝不会知道您下载了什么。您可以用任意内容拦截器或 ${ext("https://tools.google.com/dlpage/gaoptout", "Google Analytics 停用插件")}阻止它。`,
          items: [],
        },
        {
          id: "storage",
          title: "数据存储与安全",
          body: "下载列表（任务记录、文件路径、进度）存储在您设备上由 FluxDown 应用管理的本地 SQLite 数据库中，我们无法访问该数据库。下载用到社区加速，或您帮助其他用户时，「社区加速」一节所述的信息会同时发送到我们的服务器。账户数据保存在我们自己的服务器上，并通过 HTTPS 传输。网站反馈和订阅数据存储在我们 GitHub 仓库的 Issue 中，受 GitHub 隐私政策约束。",
          items: [],
        },
        {
          id: "deletion",
          title: "您的选择与账户删除",
          body: "您可以随时掌控上述数据：",
          items: [
            "随时在应用的账户设置中退出登录，或从账户中移除单台设备。",
            "在设置中开启或关闭设置同步、云端推送、匿名使用计数与 CDN 加速网络。",
            "随时在 AI 助手中删除单个或清空全部对话，并可以选择不向助手提问；保留与清理规则见上文「AI 助手」一节。",
            '您可以随时在应用中删除 FluxDown 账户：设置 → 账户 → 删除账户（需验证密码或邮箱验证码）。删除后，账户、已登录设备、同步的设置、发送的链接、推送设置与私有扩展授权将被永久移除，您的私有扩展下载记录也会一并删除；管理员对授权与撤销的操作日志会保留用于安全审计，但不再与您的账户关联；仅在法律要求时保留订单记录。已下载的文件仍保留在您的设备上。如果无法使用应用，请用账户邮箱通过<a href="{feedback}">反馈页面</a>联系我们。',
          ],
        },
        {
          id: "third-party",
          title: "第三方服务",
          body: "本网站与以下第三方服务交互：",
          items: [
            "<strong>GitHub API：</strong>在服务端用于获取发布信息和处理反馈提交。您的 IP 地址不会转发至 GitHub。",
            "<strong>字体：</strong>本网站所有网页字体均为自托管，不会向 Google Fonts 或任何第三方字体服务发起请求。",
            "<strong>AI 模型服务商：</strong>仅当您主动向 AI 助手提问时，问题内容会经 FluxDown 服务器转交给我们配置的第三方 AI 模型服务商，用于生成回答，详见上文「AI 助手」一节。",
            "<strong>阿里云（函数计算）：</strong>启用意图分类时，我们运营的意图分类器作为函数运行在阿里云函数计算上。仅当您主动向 AI 助手提问时，您的问题文字（不含图片、账户、设备与 IP 信息）会发送到该函数做一次分类，结果返回 FluxDown 服务器，详见上文「AI 助手」一节。",
          ],
        },
        {
          id: "children",
          title: "儿童隐私",
          body: "FluxDown 不会故意收集 13 岁以下儿童的任何个人信息。下载文件无需账户，可选账户只保存上文所述的数据。如果您认为有 13 岁以下儿童注册了账户，请联系我们，我们会将其删除。",
          items: [],
        },
        {
          id: "changes",
          title: "政策变更",
          body: "我们可能会不时更新本隐私政策。变更将发布在本页面，并更新修订日期。建议您定期查看本页面。",
          items: [],
        },
        {
          id: "contact",
          title: "联系我们",
          body: '如果您对本隐私政策有任何疑问，请通过我们网站的<a href="{feedback}">反馈页面</a>与我们联系。',
          items: [],
        },
        {
          id: "partnerLinks",
          title: "合作链接来源统计",
          body: "部分合作站点通过形如 <code>fluxdown.com/go/&lt;合作站&gt;</code> 的固定链接指向我们。打开该链接会在您的浏览器中保存第一方 Cookie <code>fd_src</code>（仅含合作站简称，30 天，HttpOnly），用于把您之后在本网站上的下载点击或账户注册归因到该合作站。我们只保存按合作站、按日聚合的计数（访问、下载、注册）；为了统计不重复访客，会存储由 IP 地址与日期加盐单向计算出的哈希，2 天内删除，不会为此保存您的原始 IP 地址。这些统计不会与您下载的内容、账户资料或 FluxDown 应用关联——安装与应用使用情况从不做来源归因。您可随时在浏览器中删除该 Cookie 以停止归因。",
          items: [],
        },
      ],
    },
    terms: {
      meta: {
        title: "服务条款 - FluxDown",
        description:
          "FluxDown 服务条款：FluxDown 应用、浏览器扩展、FluxCloud 与网站的许可、合理使用、付费套餐、收费方式、退款、担保与责任限制。",
      },
      eyebrow: "法律 · 条款",
      title: "服务<em>条款</em>",
      updated: "2026 年 12 月 29 日",
      intro:
        "请在使用 FluxDown 软件、浏览器扩展、FluxCloud 云端服务和网站（统称「服务」）前仔细阅读本服务条款（以下简称「条款」）。使用本服务即表示您同意受本条款约束。",
      sections: [
        {
          id: "acceptance",
          title: "条款接受",
          body: "通过下载、安装或使用 FluxDown，您同意本条款。如果您不同意，请不要使用本服务。我们保留随时更新本条款的权利，继续使用即表示接受任何更改。",
          items: [],
        },
        {
          id: "license",
          title: "许可",
          body: "FluxDown 作为免费软件提供。在遵守本条款的前提下，我们授予您一项非排他性、不可转让、可撤销的许可，允许您将本软件用于个人或商业目的。您可以：",
          items: [
            "在您拥有或控制的任意数量的设备上下载、安装和使用 FluxDown。",
            "将浏览器扩展与桌面应用配合使用。",
            "与他人分享官方下载链接。",
          ],
        },
        {
          id: "acceptable-use",
          title: "合理使用",
          body: "您同意仅将 FluxDown 用于合法目的。您不得使用本服务：",
          items: [
            "下载侵犯他人知识产权的内容，包括未经授权的受版权保护的材料。",
            "违反任何适用的地方、国家或国际法律法规。",
            "尝试对软件进行逆向工程、反编译或反汇编，除非适用法律允许。",
            "未经明确许可，以 FluxDown 名义分发修改版本的软件。",
          ],
        },
        {
          id: "community",
          title: "社区加速",
          body: "登录且账号可以使用加速时，FluxDown 会从其他用户的设备取回同一个公开文件的一部分，让下载更快。此功能随账号权益自动生效，退出登录后停止。使用即表示您接受以下事项：",
          items: [
            "<strong>发送给 FluxDown 的数据：</strong>公开下载的地址、文件大小与版本标识，本功能使用的设备标识、网络地址与传输字节数。用到社区的下载结束后，应用还会上报这次下载的结果：下载地址、文件大小、文件校验值、来自源站与来自社区的字节数、起止时间与用时、核对结果，用于发现错误的文件记录并改进调度。每次尝试连接其他设备后，会上报连接是否成功、连接方式、失败的阶段、网络类型（NAT）与各阶段用时；云端只保留汇总计数，不与账号、设备或地址关联。",
            "<strong>其他用户能看到的内容：</strong>您的公网 IP 地址、上述设备标识、所用的应用、网络类型（NAT），以及正在交换的文件；与您使用同一公网出口的用户还能看到内网地址。连接直接在两台设备之间建立。",
            "<strong>数据不一致：</strong>社区数据与源站不一致时，软件会丢弃社区数据，改从源站下载。",
            "<strong>帮助其他用户：</strong>默认关闭，需要您在账户页打开，并可随时关闭。打开后，FluxDown 会上报并上传您下载过、仍在下载目录里的公开文件，占用上行带宽和流量，运营商可能因此对您的网络限速。",
            "<strong>上传限制：</strong>上传速度与每日上传量由您自己设置，FluxCloud 不限制，也不会代您提高。",
            '这些数据的处理方式与保存期限见<a href="{privacy}#community">隐私政策</a>。',
          ],
        },
        {
          id: "ip",
          title: "知识产权",
          body: "FluxDown 名称、标志及相关品牌形象是 FluxDown 项目的知识产权。软件源代码受其各自的许可条款约束。本网站上的所有内容，包括文字、图形和设计，除另有说明外，均归 FluxDown 所有。",
          items: [],
        },
        {
          id: "warranties",
          title: "免责声明",
          body: "FluxDown 按「原样」和「可用」的基础提供，不提供任何明示或暗示的担保，包括但不限于对适销性、特定用途适用性和不侵权的暗示担保。我们不保证服务不会中断、无错误或不含有害成分。",
          items: [],
        },
        {
          id: "liability",
          title: "责任限制",
          body: "在适用法律允许的最大范围内，FluxDown 及其贡献者不对任何间接的、附带的、特殊的、后果性的或惩罚性的损害赔偿负责，也不对因您使用本服务而直接或间接产生的任何利润或收入损失、数据丢失、使用损失、商誉损失或其他无形损失负责。",
          items: [],
        },
        {
          id: "feedback",
          title: "用户内容与反馈",
          body: "当您通过网站提交反馈、错误报告或功能请求时，您授予我们非排他性的、全球范围内的、免版税的许可，允许我们使用、复制和展示该内容，以改进 FluxDown。我们不会与第三方分享您的联系信息。",
          items: [],
        },
        {
          id: "termination",
          title: "终止",
          body: "您可以随时通过卸载软件和移除浏览器扩展来停止使用 FluxDown。我们保留随时修改或终止服务的权利，恕不另行通知。终止后，本条款中因其性质应当继续有效的所有条款将继续有效。",
          items: [],
        },
        {
          id: "plans",
          title: "付费套餐、价格与计费",
          body: 'FluxDown 应用、浏览器扩展及全部本地下载功能免费。收费的只有 FluxCloud 云端服务，分为以下两种形式。当前在售套餐、价格与期限见<a href="{pricing}">定价页</a>；以付款前结账页显示的金额为最终扣款金额。',
          items: [
            "<strong>永久套餐（一次性买断）。</strong>一次付清，单笔扣款。无周期费用、无计费周期、无需续费；在 FluxCloud 服务运营期间，套餐权益持续保留在您的账户上。",
            "<strong>会员卡（期限卡）。</strong>按期一次性购买，每张卡的期限天数在定价页标注。会员卡手动续费，不会自动续费或自动扣款；续费同一张卡时从当前到期时间顺延。到期后自动回到永久套餐的权益；没有永久套餐则回到免费版。",
            "<strong>无自动扣费。</strong>我们不提供订阅制，也没有自动续费；只有您自己发起的购买才会扣款。",
            "<strong>支付方式与币种。</strong>微信支付以人民币结算；国际银行卡、Apple Pay、Google Pay 由支付服务商 Waffo 处理，以美元扣款；USDT 按结账页列出的网络支付。银行卡信息由支付服务商处理，FluxDown 不存储。",
            "<strong>升级与优惠。</strong>升级时，当前套餐已付金额可按结账页所示抵扣。活动价与推荐码优惠仅在结账页显示时适用。",
            "<strong>价格调整。</strong>我们可能调整今后购买的价格；已完成的订单不会被重新定价或再次扣款。",
            "开启「权益锁定」的套餐，已公示权益只增不减；是否锁定以套餐页标注为准。",
            "套餐限本人使用，转售、共享账号或滥用（含批量自动化下载）可限制或回收权益。",
          ],
        },
        {
          id: "refunds",
          title: "退款与取消",
          body: "套餐与会员卡属于付款确认后即时开通的数字服务。以下规则同样适用于永久套餐与会员卡（含续费订单）：",
          items: [
            "<strong>7 天退款。</strong>任一订单在付款后 7 天内，可无理由申请全额退款。退款金额为该订单实际支付金额；退款完成后，撤销该订单开通的套餐或会员卡。",
            "<strong>超过 7 天。</strong>付款满 7 天后订单不予退款，包括会员卡尚未使用的时长。",
            "<strong>始终全额退款。</strong>重复扣款，以及付款后我们无法为您开通套餐的订单，任何时候都全额退款。",
            "<strong>法定权利。</strong>本条款不限制您依适用法律享有的任何退款或撤销权利。",
            "<strong>不适用情形。</strong>因违反本条款被限制的账户，其订单不适用 7 天退款。",
            "<strong>取消。</strong>没有任何自动续费，因此无需取消订阅：会员卡到期即自然结束，除非您再次购买，否则不会再扣款。如需在 7 天内取消订单，请按下文申请退款。",
            `<strong>申请方式。</strong>请使用账户邮箱发送邮件至 ${BILLING_MAIL}，注明订单号与退款原因。我们通常在 3 个工作日内回复。退款原路退回（USDT 订单退回您提供的同网络地址），视支付渠道一般 5–10 个工作日到账。`,
            "<strong>账单争议。</strong>如认为扣款有误，请先联系我们，再向银行或发卡机构提出争议。已退款或被拒付的订单将撤销对应套餐。",
          ],
        },
        {
          id: "changes",
          title: "条款变更",
          body: "我们保留随时修改本条款的权利。更新后的条款将发布在本页面，并注明修订日期。在任何更改之后继续使用本服务即表示您接受新条款。条款变更不追溯适用于已完成的订单。",
          items: [],
        },
        {
          id: "contact",
          title: "联系我们",
          body: `账单与退款请发送邮件至 ${BILLING_MAIL}。对本服务条款的其他疑问，请通过我们网站的<a href="{feedback}">反馈页面</a>与我们联系。`,
          items: [],
        },
      ],
    },
    signing: {
      meta: {
        title: "代码签名政策 - FluxDown",
        description: "FluxDown 代码签名政策。免费代码签名由 SignPath.io 提供，证书由 SignPath Foundation 颁发。",
      },
      eyebrow: "信任 · 代码签名",
      title: "代码签名<em>政策</em>",
      updated: "2026 年 7 月 10 日",
      intro: `本项目对发布产物进行签名并分发。免费代码签名由 ${ext("https://about.signpath.io", "SignPath.io")} 提供，证书由 ${ext("https://signpath.org", "SignPath Foundation")} 颁发。`,
      pipeline: {
        caption: "signing pipeline · windows",
        steps: [
          { k: "source", v: "zerx-lab/FluxDown" },
          { k: "build", v: "GitHub Actions CI" },
          { k: "approve", v: "维护者人工审批" },
          { k: "sign", v: "SignPath · HSM 私钥" },
          { k: "publish", v: "GitHub Releases" },
        ],
      },
      sections: [
        {
          id: "what",
          title: "签名范围",
          body: "",
          items: [
            `发布在 ${ext(`${GH}/releases`, "GitHub Releases")} 上的 Windows 安装包与可执行文件（<code>.exe</code>、<code>.msi</code>）。`,
          ],
        },
        {
          id: "process",
          title: "构建与签名流程",
          body: "",
          items: [
            `所有产物均由公开仓库 ${ext(GH, "zerx-lab/FluxDown")} 通过 GitHub Actions CI 构建。`,
            "只有 CI 构建的产物才会提交给 SignPath 签名。",
            "私钥由 SignPath 保存在 HSM 中。本项目不存储、也无法访问该私钥。",
            "每一次签名请求都需要维护者明确的人工审批。",
          ],
        },
        {
          id: "roles",
          title: "团队角色",
          body: "",
          items: [
            `<strong>作者</strong>（拥有提交权限，无需额外审查即可修改仓库）：${ext("https://github.com/zerx-lab", "zerx-lab")}`,
            `<strong>审查者</strong>（所有外部 Pull Request 合并前均经过审查）：${ext("https://github.com/zerx-lab", "zerx-lab")}`,
            `<strong>审批者</strong>（每一次签名请求都需明确审批）：${ext("https://github.com/zerx-lab", "zerx-lab")}`,
          ],
        },
        {
          id: "platforms",
          title: "其他平台",
          body: "",
          items: [
            "macOS：应用与 DMG 使用 Apple Developer ID 签名（Hardened Runtime）并经 Apple 公证，公证票据已装订（staple），离线时 Gatekeeper 也能校验。",
            "Linux：产物（AppImage / deb / Arch / 便携版）目前未做加密签名，请仅从官方 GitHub Releases 页面获取。",
          ],
        },
        {
          id: "privacy",
          title: "隐私政策",
          body: 'FluxDown 不会向其他联网系统传输任何信息，除非用户或安装、运行它的人明确要求（例如在 GitHub Releases 上检查更新）。完整内容请参阅<a href="{privacy}">隐私政策</a>。',
          items: [],
        },
      ],
    },
  },
});
