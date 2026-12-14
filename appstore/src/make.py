"""Build App Store screenshots (2880x1800) from captured panel images.

Usage: python3 make.py   -> writes ../xcam-N.png via headless Chrome.
"""
import pathlib, subprocess

HERE = pathlib.Path(__file__).resolve().parent
OUT = HERE.parent
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"

CSS = """
*{box-sizing:border-box;margin:0}
html,body{width:1440px;height:900px;overflow:hidden}
body{font-family:-apple-system,BlinkMacSystemFont,"SF Pro Display",sans-serif;color:#ecebe7;
 background:radial-gradient(1100px 700px at 78% 30%,#262a33 0%,#16171c 55%,#101114 100%);
 -webkit-font-smoothing:antialiased;position:relative}
.spectrum{position:absolute;left:0;right:0;bottom:0;height:8px;display:flex}
.spectrum span{flex:1}
.copy{position:absolute;left:110px;top:0;bottom:0;width:560px;display:flex;flex-direction:column;justify-content:center}
.brand{display:flex;align-items:center;gap:14px;font-size:24px;font-weight:650;color:#a4a39e;margin-bottom:34px}
.brand img{width:44px;height:44px}
h1{font-size:68px;line-height:1.04;letter-spacing:-0.035em;font-weight:750}
p{font-size:25px;line-height:1.45;color:#a4a39e;margin-top:24px}
.pill{display:inline-block;margin-top:34px;padding:9px 18px;border:1px solid #2a2d35;border-radius:999px;
 background:#1b1d23;color:#f3a43b;font-size:18px;font-weight:600;align-self:flex-start}
.stage{position:absolute;right:120px;top:0;bottom:0;width:560px}
.menubar{position:absolute;left:0;right:0;top:0;height:30px;background:rgba(40,42,48,.85);
 border-bottom:1px solid rgba(255,255,255,.06);font-size:14px;color:#d6d5d0}
.menubar .clock{position:absolute;right:22px;top:6px}
.menubar .item{position:absolute;top:3px;width:30px;height:24px;border-radius:5px;background:rgba(255,255,255,.18);display:grid;place-items:center}
.menubar .item img{width:18px;height:18px}
.panel{position:absolute;top:36px;border-radius:14px;box-shadow:0 30px 80px rgba(0,0,0,.6),0 0 0 1px rgba(255,255,255,.07)}
"""

SPECTRUM = '<div class="spectrum">' + "".join(
    f'<span style="background:{c}"></span>' for c in ["#e46f2c", "#f3a43b", "#f6cd52", "#3f6fa6", "#3f8f7a", "#c7434b"]
) + "</div>"


MENUBAR = (
    '<div class="menubar"><span class="item" style="left:{x}px"><img src="favicon.png" alt=""></span>'
    '<span class="clock">Mon 14 Dec&nbsp;&nbsp;4:45 PM</span></div>'
)


def stage(kind, img, w):
    """The right-hand side: a menu-bar panel, a window, or a zoomed crop of the panel."""
    if kind == "panel":
        x = 1440 - 180 - w
        return MENUBAR.format(x=x + 8) + f'<img class="panel" src="{img}" style="width:{w}px;left:{x}px">'
    if kind == "window":
        # Window captures include macOS's shadow (transparent margin), so no extra frame.
        return f'<img src="{img}" style="position:absolute;width:{w}px;right:70px;top:50%;transform:translateY(-50%)">'
    if kind == "crop":
        # Crop of the 340-wide panel capture: rows 395..683 (focus mode to WB shift), scaled up.
        scale = w / 340
        top, height = 395, 288
        return (f'<div class="panel" style="left:{1440 - 140 - w}px;top:50%;transform:translateY(-50%);width:{w}px;'
                f'height:{height * scale:.0f}px;overflow:hidden;background:#1e1e1e">'
                f'<img src="{img}" style="width:{w}px;margin-top:-{top * scale:.0f}px"></div>')
    raise ValueError(kind)


def page(title, body, pill, kind, img, w):
    return f"""<!DOCTYPE html><html><head><meta charset="utf-8"><style>{CSS}</style></head><body>
<div class="copy">
  <div class="brand"><img src="icon.png" alt="">xcam Live</div>
  <h1>{title}</h1>
  <p>{body}</p>
  {f'<span class="pill">{pill}</span>' if pill else ''}
</div>
{stage(kind, img, w)}
{SPECTRUM}
</body></html>"""


FAST = "⚡ Blazingly fast · Written in Rust · Aura 1000+"
SHOTS = [
    # (file, title, body, pill, kind, image, css width)
    ("xcam-1-live", "Your Fujifilm X camera, as a Mac webcam.",
     "Real glass, real depth of field. xcam streams your camera's live view over one USB cable and shows it as a camera called “xcam”.",
     FAST, "panel", "panel-live.png", 340),
    ("xcam-2-apps", "Works in every video app.",
     "Pick “xcam” in FaceTime, Zoom, Google Meet, Teams, OBS, Photo Booth, Chrome, Brave or Safari, just like a built-in webcam.",
     None, "window", "photobooth.png", 760),
    ("xcam-3-controls", "Camera controls in your menu bar.",
     "Change film simulation, white balance, colour temperature and focus mode on the camera itself, without touching it.",
     None, "crop", "panel-live.png", 520),
    ("xcam-4-idle", "Plug in<br>and go.",
     "Open xcam from the menu bar, connect your Fujifilm X camera over USB in tether mode, and it goes live. No drivers, no capture card.",
     "🔒 No data collected · Video never leaves your Mac", "panel", "panel-idle.png", 340),
]


def main():
    for name, title, body, pill, kind, img, w in SHOTS:
        if not (HERE / img).exists():
            print(f"skip {name}: {img} not captured yet")
            continue
        html = HERE / f"{name}.html"
        html.write_text(page(title, body, pill, kind, img, w))
        png = OUT / f"{name}.png"
        subprocess.run([CHROME, "--headless=new", "--disable-gpu", "--hide-scrollbars",
                        "--force-device-scale-factor=2", "--window-size=1440,900",
                        f"--screenshot={png}", html.as_uri()], check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        print("wrote", png)


if __name__ == "__main__":
    main()
