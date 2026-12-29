# justtherecipe

A small self-hosted web app: paste a link to a recipe page and see only the recipe. Save the ones you like to a family cookbook. It is written in Rust and runs as one small container.

## Run it on Unraid

Merging to `main` builds the container image and publishes it as `ghcr.io/fiala06/justtherecipe:latest`.

1. Wait for the **Build** run on the repository's Actions tab to finish.
2. In Unraid, open **Docker** and choose **Add Container**.
3. Set **Name** to `justtherecipe` and **Repository** to `ghcr.io/fiala06/justtherecipe:latest`. Leave **Network Type** on `Bridge`.
4. Choose **Add another Path, Port, Variable**, pick **Port**, and set **Container Port** to `8080` and **Host Port** to any free port, such as `8090`. If the container won't start because the port is already in use, pick another host port.
5. Choose **Add another Path, Port, Variable** again, pick **Path**, and set **Container Path** to `/data` and **Host Path** to `/mnt/user/appdata/justtherecipe`. Saved recipes live there. Without it the app still shows recipes but won't save any, because an update would delete them.
6. Optional: turn on **Advanced View** and set **WebUI** to `http://[IP]:[PORT:8080]/`, exactly as written. Unraid fills in the address and host port, and the container's icon then gets a **WebUI** link. Set **Icon URL** to `https://raw.githubusercontent.com/Fiala06/justtherecipe/main/static/icon.png`.
7. Choose **Apply**, then open `http://<your server>:8090`.

If Unraid says access to the image is denied, the package is still private. On GitHub, open the package from your profile's **Packages** tab, then **Package settings**, and change its visibility to public.

To update later, use **Check for Updates** on Unraid's Docker page.

The app has no login. Keep it on your home network or behind a VPN rather than opening it to the internet.

## Your cookbook

The box at the top of the first page does two things. Paste a link to open that recipe, or type to search your saved recipes by name or ingredient.

- **Edit:** open a saved recipe and choose **Edit** to change it right where it is shown, photo included. Each ingredient and step has its own box. Press Enter for a new box, Backspace in an empty one to remove it, and Alt with the up or down arrow to move it. You can also drag a box by its dots, or use the small buttons on the box you are in.
- **Servings:** change the number above the ingredients and the amounts follow. The saved recipe stays as it was, and amounts inside the instructions are not changed.
- **Colors:** choose light, dark or automatic in the **⋯** menu at the top of the page. Each device remembers its own choice.
- **Save:** open a recipe from its link and choose **Save to cookbook**. Its photo is copied too, when the site allows it.
- **Type in a recipe:** choose **New recipe** at the top of the page, for recipes that have no link.
- **Collections:** group recipes, such as "Smoker" or "Weeknight". Choose **New collection**, then tick the recipes in it.
- **Units:** switch a recipe between US and metric. Oven temperatures change too. Cups become millilitres, since their weight depends on the ingredient. Package sizes stay as written.
- **Import:** choose **Import recipes** in the **⋯** menu and choose a `.json` export. Recipes you already have are skipped, so importing twice is safe.
- **Back up:** copy the folder mapped to `/data`. It holds the recipes, photos and grocery list. The **⋯** menu can also download the recipes, without photos, as a file that can be imported again.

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

## Groceries

There is one grocery list, shared by everyone who uses the app. **Add to grocery list** on a recipe adds its ingredients for the servings shown, except the ones you have ticked. Adding the same recipe again replaces its lines. Because the app is only on your home network, use **Copy list** to take the list to the shop in a note or message.

## Check which sites work

Open the container's console on the server, or run this from Unraid's terminal with any links you like:

```sh
docker exec justtherecipe /justtherecipe check https://example.com/some-recipe https://example.org/another
```

It prints what it found for each link, or why it failed.

## How it finds the recipe

1. Recipe data that sites embed for search engines (schema.org JSON-LD, then microdata).
2. If there is none, the lists under headings such as "Ingredients" and "Directions".

Pages that only show the recipe after running JavaScript, and sites that block anything but a regular browser, won't work.

## Links into your home network are blocked

The server opens whatever link is pasted, so it only connects to public IPv4 addresses on ports 80 and 443. This is checked again on every redirect. IPv6 is not used, because devices at home often have public-looking IPv6 addresses.

## Settings

| Variable | Default | Meaning |
| --- | --- | --- |
| `PORT` | `8080` | Port the app listens on inside the container |
| `USER_AGENT` | Names this app | How the app identifies itself to recipe sites |
| `DATA_DIR` | `/data` | Folder for saved recipes. Setting it turns off the check that the folder is mapped |
| `PUID`, `PGID` | `99`, `100` | User and group that own the saved files. The defaults are Unraid's `nobody:users` |

The container starts as root only to take ownership of the mapped folder, then switches to that user.

## Development

```sh
DATA_DIR=./data cargo run    # http://localhost:8080
cargo test
```
