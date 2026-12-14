# Samsung Device Image Bot

A Telegram bot for official Samsung product images, the ones Samsung's own
apps show (Settings → About phone, Galaxy Wearable, SmartThings), straight
from Samsung's servers. It also watches models and finds new devices:

- **/image** a model number and get its image, with a button per colour and
  the original PNG as a file: 1920×1280 from Samsung's shop gallery where
  there is one, else the 330×330 from Samsung's product store.
- **/watch** a model that only has Samsung's placeholder image so far (for
  example an unreleased phone): the bot checks it once a day and messages the
  chat when its images change.
- **Device finder:** once a day it asks Samsung about every model number of
  each series (`SM-S???B`: `SM-S000B` to `SM-S999B`; by default Galaxy S, A, M,
  Z Fold/Flip and Tab) and posts the new ones, with every colour, to a channel.

How it finds the images is under [Where the images come
from](#where-the-images-come-from);
[Samsung_Device_Image](https://github.com/JeyKul/Samsung_Device_Image) has the
same lookup as a website. Written in Rust; the database is one SQLite
file next to the bot.

## Credit required

Free to use, but wherever you use it, name it. If you publish or show an
image or anything else you got through this bot (an article, a post, a video,
a shop listing, an ad, an app, a website), credit it there:

> Image: Samsung Device Image by JeyKul (github.com/JeyKul/Samsung_Device_Image)

A line in the caption, the description, the credits or the image's source line
is enough. A website, app or bot built on this code must show the same credit
to its users. The images themselves still belong to Samsung. The full terms
are in [LICENSE](LICENSE).

Every image the bot sends has the credit in its caption, and the original PNG
files carry it inside them (PNG text chunks `Source`, `Copyright`, `Disclaimer`).

## Commands

| Command | |
|---|---|
| `/image SM-S928B` | images and colours (`/image SM-S928B ZT` for one colour); a bare model number in a private chat does the same |
| `/watch SM-S958B` | message this chat when its images change |
| `/unwatch SM-S958B` | stop that |
| `/list` | what this chat watches |
| `/check` | check this chat's watched models now |
| `/subscribe` | get every new device the finder finds, as an album with all colours, and again when real images replace a placeholder |
| `/unsubscribe` | stop that |

**Inline mode:** type `@yourbot SM-S958B` (or a name like `Galaxy S27 Ultra`,
optionally followed by a colour such as `ZK`) in any chat and pick an image to
send. Turn it on with @BotFather → `/setinline`.

All of it works in private chats, groups and channels. In a group, add the bot
and use the commands with `/` (Telegram doesn't pass other group messages to
bots). In a channel, make the bot an admin that may post, then post
`/subscribe`. If the bot isn't allowed there yet, it answers with the chat's ID
for an admin to `/allow`.

Galaxy phones, tablets and wearables: the model number (`SM-T970`). A full
product code (`SM-S918BZKWXSP`) opens in the device's own colour. Galaxy
Books, SmartTags, TVs and appliances: the full product code from the label or
box (`NP960XFG-KA1US`, `EI-T5600BBEGEU`, `RF23A9771SR/AA`); a Galaxy Book also
by its bare model number (`NP750XQA`).

Admins (`ADMIN_USER_IDS`) also have these. Users they `/approve` get all of them but `/allow`, `/disallow`, `/approve` and `/unapprove`:

| Command | |
|---|---|
| `/allow @username` or `/allow 123456789` | let a user or group use the bot (in reply to someone's message, or to one of theirs forwarded to the bot: that person; in a group: `/allow` alone) |
| `/disallow @username` or `/disallow 123456789` | take that back, with its watches |
| `/approve @username` or `/approve 123456789` | give a user the commands below (or in reply to their message); they also may use a private bot |
| `/unapprove @username` or `/unapprove 123456789` | take that back |
| `/users` | who is allowed and approved, and who gets that on first contact |
| `/checkall` | run the daily check now (one `/checkall` at a time; approved users one every 2 minutes) |
| `/checkall SM-S95xx` | which model numbers of a pattern Samsung knows, by name (Galaxy S27, +, Pro, Ultra), and whether each has real images or still Samsung's placeholder, with a button per device. `x` is any digit; an `x` right after the three-digit number is any usual variant (B, U, U1, N, 0, W, E); up to 10,000 numbers (`SM-Sxxxx`: 7000). Devices seen with real images before (by `/checkall` or the device finder) are skipped, as the placeholder never comes back: `/checkall SM-Sxxxx all` includes them. One request at a time (`SM-Sxxxx` takes about 3 minutes), as thousands in a few minutes make Samsung stop answering. The waiting message updates every 10 s with progress, time left and what was found so far. Its device buttons: one press per 15 s for approved users |
| `/discover` | run the device finder now |
| `/stats` | watch counts, last check, whether the product API answers |
| `/broadcast text` | send a message (HTML) to everyone who has used the bot (`/start`, a command, a button or an inline search) and to every watching, subscribed or allowed chat; you get it first, so broken HTML stops it there |

Someone who isn't allowed gets their ID from the bot, to send to an admin.
Telegram doesn't tell bots who a @username is, so the bot remembers the
usernames of everyone who writes to it: `/allow @username` works at once for
them, and anyone else is let in the first time they write to the bot.

## Set up

1. Create a bot with [@BotFather](https://t.me/BotFather) and copy its token.
2. Your Telegram user ID: message [@userinfobot](https://t.me/userinfobot).
3. For channel posts: create a channel, add the bot as an admin that may post,
   and put the channel's `@name` in `CHANNEL_ID`.
4. `cp .env.example .env` and fill it in. `.env` is gitignored.

Settings (`.env`):

| Key | |
|---|---|
| `TELEGRAM_BOT_TOKEN` | from @BotFather |
| `ADMIN_USER_IDS` | comma-separated user IDs |
| `PUBLIC` | `true`: anyone may use the bot; `false` (default): admins and allowed chats |
| `SCAN_PROXY` | optional: a proxy with its own VPN exit (`http://127.0.0.1:8889`) for bulk scans, `/checkall` patterns and the device finder. They get their own product API session and rate limit pause, so a scan Samsung limits never touches normal lookups; nothing switches between the two |
| `CHANNEL_ID` | your own channel (`@name` or `-100…` ID), always subscribed; with no channel and no subscribers the admins get the finds |
| `DISCOVER` | device finder patterns, each `?` any digit; default `SM-S???B,SM-A???B,SM-M???B,SM-F???B,SM-X???,SM-X???B,SM-T???`; `OFF` to disable |
| `INLINE_CACHE_CHAT` | chat (numeric ID) that inline-mode images are uploaded to once and deleted from again; default: the first admin |
| `CHECK_INTERVAL_HOURS` | default `24` |
| `DATABASE_PATH` | default `bot.db` |
| `RUST_LOG` | default `info` |

## Run it on Arch Linux

```sh
sudo pacman -S --needed rust base-devel git
git clone https://github.com/JeyKul/Samsung_Device_Image_Bot
cd Samsung_Device_Image_Bot
cp .env.example .env && nano .env
./install.sh
```

`install.sh` builds the bot and installs a systemd service that runs it from
this folder as your user, so `.env` and `bot.db` stay here.

```sh
journalctl -u samsung-device-image-bot -f   # logs
./install.sh update                          # git pull, rebuild, restart
./install.sh uninstall                       # remove the service (keeps .env and bot.db)
```

Without systemd: `cargo run --release`.

## How the watcher works

For each watched model it downloads every colour's 330×330 store image (not
the full-resolution one, which is only looked up when an image is sent) and keeps a
SHA-256 of each. A change in any of them, or a colour that appears or
disappears, is reported to every chat that watches the model. Samsung's
placeholder for devices without pictures is one small grey phone shared by
every colour (15,714 bytes for the Galaxy S27 Ultra), which is how the bot
tells placeholders from real images.

The device finder sends Samsung the model numbers its patterns stand for (100
per request; 70 requests a day with the default patterns) and remembers which
exist. A pattern's first run only records what is already there, watching the
models that still show a placeholder; after that, every new model is posted
and watched.

## Where the images come from

The bot asks Samsung as little as it can (the same method as
[Samsung_Device_Image](https://github.com/JeyKul/Samsung_Device_Image), and as
the device picture in [Galaxy Companion](https://github.com/agcarbajo/galaxy-companion)):

1. **Which colours exist:** one request to Samsung's public support search
   for the model (the UK, German or Indian storefront; the US one for `U`/`U1`/`W`
   models, Korea for `N`, China and Hong Kong for `SM-?####`). It lists the
   model's real retail codes (`SM-S928BZKGEUB`, ...), whose two letters after
   the model are the colour. Korea's search answers five codes at most, so for
   Korean models the bot reads Samsung Korea's support sitemap, at most once a day.
2. **The images:** for each colour, one small JSON from the public product
   store Samsung Account uses for device pictures
   (`https://resources.samsungosp.com/v1/products/<code>.json`, static files on
   CloudFront, no account or token), and a HEAD request for the image size.
3. **Only what the store lacks** (an unreleased model with Samsung's
   placeholder, or a colour the store has under no code tried) goes to the
   product API Samsung's Settings app uses, with a made-up device's token, as
   one batched request for real codes. The device finder uses that API too,
   100 model numbers per request.

No colour codes are guessed any more: the old way asked Samsung's product API
about all 676 two-letter codes for every model. Every colour found is saved
with its product code, so a colour a storefront stops listing still works.

The images belong to Samsung.

## License

MIT with an attribution clause: see [LICENSE](LICENSE). Credit
"Samsung Device Image by JeyKul" wherever you use it.

### When Samsung rate limits the product API

Too many product API requests in a short time (several full `/checkall SM-Sxxxx`
searches, December 2026) make Samsung drop the bot's requests to
`odm.samsungcloud.com` for a while (about 20 minutes that time); the rest of
Samsung Cloud keeps answering. The bot notices (no answer, a dropped
connection, 429), leaves the product API alone for 10, 20, 40, then every 60
minutes between tries, and messages admins and approved users when that
starts and ends. Lookups keep working through the store meanwhile; a pattern
`/checkall` answers with the wait, an admin's tries the API once first.
