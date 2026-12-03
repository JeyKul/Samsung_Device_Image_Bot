# Samsung Device Image Bot

A Telegram bot for official Samsung product images, the ones Samsung's own
apps show (Settings → About phone, Galaxy Wearable, SmartThings), straight
from Samsung's servers. It also watches models and finds new devices:

- **/image** a model number and get its image, with a button per colour and
  the original PNG as a file.
- **/watch** a model that only has Samsung's placeholder image so far (for
  example an unreleased phone): the bot checks it once a day and messages the
  chat when its images change.
- **Device finder:** once a day it asks Samsung about every model number of a
  series (`SM-S9#?B`: every Galaxy S generation and variant) and posts the new
  ones, with every colour, to a channel.

The Samsung API is described in
[Samsung_Device_Image](https://github.com/JeyKul/Samsung_Device_Image), which
has the same lookup as a website. Written in Rust; the database is one SQLite
file next to the bot.

## Commands

| Command | |
|---|---|
| `/image SM-S928B` | images and colours (`/image SM-S928B ZT` for one colour); a bare model number in a private chat does the same |
| `/watch SM-S958B` | message this chat when its images change |
| `/unwatch SM-S958B` | stop that |
| `/list` | what this chat watches |
| `/check` | check this chat's watched models now |

Galaxy phones, tablets and wearables: the model number (`SM-T970`). A full
product code (`SM-S918BZKWXSP`) opens in the device's own colour. Galaxy
Books, SmartTags, TVs and appliances: the full product code from the label or
box (`NP960XFG-KA1US`, `EI-T5600BBEGEU`, `RF23A9771SR/AA`).

Admins (`ADMIN_USER_IDS`) also have:

| Command | |
|---|---|
| `/allow 123456789` | let a user or group use the bot (in a group: `/allow` alone) |
| `/disallow 123456789` | take that back, with its watches |
| `/users` | who is allowed |
| `/checkall` | run the daily check now |
| `/discover` | run the device finder now |
| `/stats` | watch counts, last check |

Someone who isn't allowed gets their ID from the bot, to send to an admin.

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
| `CHANNEL_ID` | `@name` or `-100…` ID for finds and changes; empty: the admins get them |
| `DISCOVER` | device finder patterns, `#` = generation, `?` = variant digit; `OFF` to disable |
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

For each watched model it downloads every colour's 330×330 image and keeps a
SHA-256 of each. A change in any of them, or a colour that appears or
disappears, is reported to every chat that watches the model. Samsung's
placeholder for devices without pictures is one small grey phone shared by
every colour (15,714 bytes for the Galaxy S27 Ultra), which is how the bot
tells placeholders from real images.

The device finder sends Samsung the model numbers its patterns stand for (100
per request) and remembers which exist. Its first run only records what is
already there, watching the models that still show a placeholder; after that,
every new model is posted and watched.

The images belong to Samsung.
