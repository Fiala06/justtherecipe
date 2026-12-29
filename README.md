<div align="center">

<img src="static/icon.svg" width="96" alt="">

# justtherecipe

**Paste a link to a recipe page and see just the recipe.**<br>
Keep the good ones in a family cookbook on your own server.

[Install on Unraid](#install-on-unraid) · [Using it](#using-it) · [Settings](#settings)

<picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/home-dark.png">
<img src="docs/home-light.png" width="860" alt="The first page: one box for links and searches, a row of collections, and a grid of recipe photos">
</picture>

</div>

## What it does

- **Just the recipe.** Ingredients and steps, without the life story, pop-ups and ads.
- **A family cookbook.** Save recipes with their photos, or type in your own.
- **One box for everything.** Paste a link to open it, or type to search by name or ingredient.
- **Any number of servings.** Change the number and the amounts follow, in US or metric units.
- **Shared grocery list.** Add a recipe's ingredients, minus what you already have.
- **Easy editing.** Change a recipe right where you read it, and drag steps and ingredients into order.
- **Collections, printing, light and dark.** Comfortable on phones as well as computers.
- **Small and private.** One Rust program in one container. No accounts and no tracking.

| Read | Edit |
| --- | --- |
| <img src="docs/recipe.png" alt="A recipe with its ingredients scaled to eight servings, beside numbered steps"> | <img src="docs/editor.png" alt="The same recipe being edited, with an ingredient being dragged to a new place"> |

<p align="center">
<img src="docs/phone-home.png" width="250" alt="The cookbook on a phone in dark mode">
<img src="docs/phone-recipe.png" width="250" alt="A recipe on a phone in dark mode">
<img src="docs/phone-groceries.png" width="250" alt="The grocery list on a phone, with two items ticked">
</p>

<p align="center"><sub>The recipes and pictures in these screenshots are made up.</sub></p>

## Install on Unraid

> [!IMPORTANT]
> The app has no login. Keep it on your home network or behind a VPN rather than opening it to the internet.

1. In Unraid, open **Docker** and choose **Add Container**.
2. Set **Name** to `justtherecipe` and **Repository** to `ghcr.io/fiala06/justtherecipe:latest`. Leave **Network Type** on `Bridge`.
3. Choose **Add another Path, Port, Variable**, pick **Port**, and set **Container Port** to `8080` and **Host Port** to any free port, such as `8090`. If the container won't start because the port is already in use, pick another host port.
4. Choose **Add another Path, Port, Variable** again, pick **Path**, and set **Container Path** to `/data` and **Host Path** to `/mnt/user/appdata/justtherecipe`. Saved recipes live there. Without it the app still shows recipes but won't save any, because an update would delete them.
5. Optional: turn on **Advanced View** and set **WebUI** to `http://[IP]:[PORT:8080]/`, exactly as written. Unraid fills in the address and host port, and the container's icon then gets a **WebUI** link. Set **Icon URL** to `https://raw.githubusercontent.com/Fiala06/justtherecipe/main/static/icon.png`.
6. Choose **Apply**, then open `http://<your server>:8090`.

To update later, use **Check for Updates** on Unraid's Docker page.

### Other servers

```sh
docker run -d --name justtherecipe --restart unless-stopped \
  -p 8090:8080 -v /path/to/justtherecipe:/data \
  ghcr.io/fiala06/justtherecipe:latest
```

Outside Unraid, set `PUID` and `PGID` to the user that should own the files. See [Settings](#settings).

## Using it

| To | Do this |
| --- | --- |
| Save a recipe | Paste its link, then choose **Save to cookbook**. The photo is copied too, when the site allows it. |
| Add your own | Choose **New recipe**. |
| Edit | Open a saved recipe and choose **Edit**. Enter starts a new box, and Backspace in an empty one removes it. Move boxes by dragging the dots, with the small buttons, or with Alt and the arrow keys. |
| Change servings | Use the number above the ingredients. The saved recipe stays as it was, and amounts inside the steps don't change. |
| Change units | Choose **US** or **Metric** above the ingredients. Oven temperatures change too. Cups become millilitres, since their weight depends on the ingredient, and package sizes stay as written. |
| Group recipes | Choose **New collection**, name it, and tick its recipes. |
| Shop | Tick what you already have, then choose **Add to grocery list**. Everyone shares one list. **Copy list** puts it in a message or note, since the app only works at home. |
| Switch light and dark | Open the **⋯** menu. Each device remembers its own choice. |

### Back up and import

Copy the folder mapped to `/data` to back up everything: recipes, photos and the grocery list. The **⋯** menu can also download the recipes, without photos, and import them again. Recipes you already have are skipped, so importing twice is safe.

<details>
<summary>What an import file looks like</summary>

An import file looks like this. Only a title and either ingredients or steps are required:

```json
{
  "recipes": [
    {
      "title": "Garlic toast",
      "source_url": "https://example.com/garlic-toast",
      "image_url": "https://example.com/garlic-toast.jpg",
      "servings": "4 servings",
      "total_time": "10 min",
      "ingredients": [{ "name": null, "items": ["Bread", "Garlic butter"] }],
      "steps": [{ "name": null, "items": ["Spread.", "Toast."] }],
      "notes": "Good with soup.",
      "collections": ["Weeknight"]
    }
  ]
}
```

</details>

## Settings

| Variable | Default | Meaning |
| --- | --- | --- |
| `PORT` | `8080` | Port the app listens on inside the container |
| `USER_AGENT` | Names this app | How the app identifies itself to recipe sites |
| `DATA_DIR` | `/data` | Folder for saved recipes. Setting it turns off the check that the folder is mapped |
| `PUID`, `PGID` | `99`, `100` | User and group that own the saved files. The defaults are Unraid's `nobody:users` |

The container starts as root only to take ownership of the mapped folder, then switches to that user.

## Good to know

### How it finds the recipe

1. Recipe data that sites embed for search engines (schema.org JSON-LD, then microdata).
2. If there is none, the lists under headings such as "Ingredients" and "Directions".

Pages that only show the recipe after running JavaScript, and sites that block anything but a regular browser, won't work.

### Check which sites work

Open the container's console on the server, or run this from Unraid's terminal with any links you like:

```sh
docker exec justtherecipe /justtherecipe check https://example.com/some-recipe https://example.org/another
```

It prints what it found for each link, or why it failed.

### Links into your home network are blocked

The server opens whatever link is pasted, so it only connects to public IPv4 addresses on ports 80 and 443. This is checked again on every redirect. IPv6 is not used, because devices at home often have public-looking IPv6 addresses.

## Development

```sh
DATA_DIR=./data cargo run    # http://localhost:8080
cargo test
```

Every change merged to `main` is tested, built and published as `ghcr.io/fiala06/justtherecipe:latest`.
