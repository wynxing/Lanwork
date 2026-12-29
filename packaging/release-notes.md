Lanwork __VERSION__

## 更新

自 v0.5.8 以来。

### 快速便签 /note

在搜索条输入 `/note 标题` 后，输入框下方显示便签预览并可按 Enter 创建并打开悬浮窗聚焦正文。只有 `/note` 或后面全是空白时不提交，`/notes` 仍按普通搜索处理。收集期间不向文件索引发查询，输入法组合态的 Enter 和重复按键不会触发重复创建；按 Esc、失焦或再按热键收起时保留草稿。

### 失败重试不重复

保存失败时保留输入并显示错误。如果便签已经保存但悬浮窗没有打开，界面会保留输入并提示「便签已保存，悬浮失败」：不改文字再按 Enter（或收起再开后按 Enter）只重试打开同一篇便签的悬浮窗，不会重复创建第二篇；修改文字后按新草稿创建。

### 复制正文与加入收纳

便签结果菜单（右键，或光标在输入末尾按 `→`）顺序更新为「悬浮」「复制正文」「加入收纳…」。「复制正文」保留多行换行，正文为空或只有空白时置灰不可点，复制失败时在搜索条状态行显示错误。「加入收纳…」只保存便签的稳定 ID 引用并按同组去重，成功提示「已加入收纳」，已存在提示「已在收纳中」，不复制正文；移除引用或删除分组不影响原便签。收纳页和收纳悬浮窗会区分显示回收站便签和「便签已失效」。

旧版无法识别收纳中的便签引用。若要降级，请先备份数据，旧版重新保存分组时可能丢失这些引用，便签原文不受影响。

本版本聚焦快速便签功能，尚不代表已完成 Windows 11 实机交互验收或性能测量达标。

## 安装版

主要下载：`Lanwork-Setup-__VERSION__.exe`

按当前用户安装，不需要管理员权限。不安装 WebView2，也不安装 Windows App Runtime。开始菜单里的 Lanwork 快捷方式带通知用的 AppUserModelID 和激活 CLSID。卸载会去掉这些注册项，以及开机启动里名为 Lanwork 的项，不会删除文档中的 Lanwork 数据目录。

## 便携版

附加下载：`Lanwork-__VERSION__-portable-x64.zip`

压缩包里是同一套程序文件，不含安装程序。

## 第三方许可

安装目录和便携版压缩包里有这些文件，仓库里也有原文：

- [Everything-SDK-LICENSE.txt](https://github.com/wynxing/Lanwork/blob/__TAG__/third_party/everything/sdk/LICENSE.txt)、[Everything-SDK3-LICENSE.txt](https://github.com/wynxing/Lanwork/blob/__TAG__/third_party/everything/sdk3/LICENSE.txt)：voidtools Everything SDK。可以免费使用、复制、修改、合并、发布、分发、再许可和销售，须保留版权声明和许可声明。
- [Unicode-LICENSE.txt](https://github.com/wynxing/Lanwork/blob/__TAG__/third_party/unihan/LICENSE.txt)：Unicode License v3。拼音数据来自 Unicode 18.0.0 Unihan。

## 界面

界面使用 Slint 1.18.1，许可证是 [Slint Royalty-free 2.0](https://github.com/slint-ui/slint/blob/v1.18.1/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md)。

[![Made with Slint](https://github.com/wynxing/Lanwork/raw/__TAG__/third_party/slint/MadeWithSlint-logo-whitebg.png)](https://slint.dev)

[Slint](https://slint.dev)

这个安装包没有代码签名。设置里可以检查更新；不会自动下载，也不会自动安装。
