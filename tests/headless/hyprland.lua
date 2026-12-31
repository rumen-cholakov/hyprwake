-- What the suite needs and nothing else: exact geometry, no animation.
hl.config({
  misc = { disable_hyprland_logo = true, disable_splash_rendering = true, force_default_wallpaper = 0, disable_autoreload = true },
  animations = { enabled = false },
  decoration = { blur = { enabled = false }, shadow = { enabled = false } },
  dwindle = { preserve_split = true },
})
hl.monitor({ output = '', mode = 'preferred', position = 'auto', scale = 1 })
