# Lanwork 公开发布页核对记录

2026-12-29（UTC） · [#219](https://github.com/wynxing/Lanwork/issues/219)，原 #31 的徽标与链接部分

## 结果

| 发布页 | 未登录页面 | 徽标图像 | 徽标和文字链接 |
| --- | --- | --- | --- |
| [v0.5.0](https://github.com/wynxing/Lanwork/releases/tag/v0.5.0) | HTTP 200 | [PNG](https://github.com/wynxing/Lanwork/raw/v0.5.0/third_party/slint/MadeWithSlint-logo-whitebg.png)，424 × 194 | 均指向 [Slint](https://slint.dev/) |
| [v0.5.8](https://github.com/wynxing/Lanwork/releases/tag/v0.5.8) | HTTP 200 | [PNG](https://github.com/wynxing/Lanwork/raw/v0.5.8/third_party/slint/MadeWithSlint-logo-whitebg.png)，424 × 194 | 均指向 [Slint](https://slint.dev/) |

## 核对方法和限制

浏览器原有 GitHub 会话已登录。核对公开访问时，用浏览器以 `credentials: omit` 分别请求发布页与图片，确认两页均返回 GitHub 的 `logged-out` 页面并含登录入口。取各自的发布说明，在浏览器中临时渲染该段正文，检查图片解码、是否在视口内以及两处链接的目标。两版徽标和文字均可见。另在原始 v0.5.0 页面核对了实际显示。没有在独立的未登录窗口整页截图，也没有退出已有账号。

v0.5.8 的图片首次解码失败。重新请求两版图片，分别收到 HTTP 200 和 12,351 字节的 PNG，再次匿名渲染均成功。未查明首次失败原因。

## 仍需跟进

[安装器](https://github.com/wynxing/Lanwork/blob/fa1ad12c6fa04e80e8fdce9f0fb52dfe10db009e/packaging/lanwork.iss#L33-L34) 中的 6.1 是编译器下限。[架构文档](https://github.com/wynxing/Lanwork/blob/fa1ad12c6fa04e80e8fdce9f0fb52dfe10db009e/docs/architecture.md#L44) 中的 Windows 11 Build 22621 用于判断能否启用亚克力背景。产品最低系统版本仍待确定，安装器与程序的版本判断尚未联合验收。此记录只覆盖发布页，不覆盖 Windows 实机性能、升级或其他发布条件。
