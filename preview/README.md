# 界面预览

## 同一个背景，两种边缘

<table>
<tr><th>实时折射</th><th>实时折射和精确折射</th></tr>
<tr><td><img src="49-dock-liquid-diffusion.png" alt="单层遮罩的实时效果"></td><td><img src="50-dock-liquid-live.png" alt="双层遮罩的实时效果"></td></tr>
</table>

两张图由相同的前景布局和测试背景生成，使用 Windows 合成器。看图时可以沿着底板上边缘观察，特别留意红色与蓝色交界处。不同显示器缩放下，轮廓宽度和可见细节会有差异。

## 深浅主题

![深色背景上放大的图标](41-dock-liquid-glass-dark.png)

![浅色背景上的同一组图标](42-dock-liquid-glass-light.png)

## 操作与设置

| 交互 | 查看 |
| --- | --- |
| 右键与拖动 | [项目菜单](05-dock-menu.png) · [空白区域菜单](28-dock-bg-menu.png) · [拖动排序](07-dock-drag.png) |
| 背景风格 | [轻量液态玻璃](43-dock-liquid-lite-dark.png) · [极简现代玻璃](44-dock-modern-light.png) · [极光](45-dock-aurora-dark.png) |
| 设置中心 | [浅色外观](51-settings-liquid-light.png) · [深色外观](55-settings-liquid-dark.png) · [搜索](54-settings-liquid-search-light.png) |
| 按住控件 | [开关](52-settings-liquid-switch-light.png) · [滑块](53-settings-liquid-slider-light.png) · [分段选择](60-settings-tabs-held-light.png) |

## 重新生成

在源码根目录执行 `pwsh -File scripts/render.ps1`，查看 `target/render-gallery`。确认内容正确后，指定 `-Output preview` 可以更新仓库内的同名图片。安装器图片和 GIF 独立维护。详见[预览与测试](../docs/TESTING.md)。
