Lanwork __VERSION__

## 更新

自 v0.5.7 以来。

### 直接打开路径

输入 `C:\tmp` 后按 Enter，直接打开这个文件夹。要浏览里面的内容，按 Tab 或在末尾加上 `\`。输入完整文件路径也能直接打开文件。浏览路径时不再混入网页搜索和全盘搜索结果。

### 商店应用与应用墙

搜索和应用墙都能找到更多 Microsoft Store 应用和系统自带应用。新装应用没有出现时，可以在应用墙按 F5，或在「设置 → 其他」里点「刷新应用」。应用墙新增「常用」和「最近使用」，各显示最多 12 项。

### 自定义应用与搜索

在「设置 → 自定义应用」里选择程序或粘贴 `.exe` 路径，填写名称、启动参数、工作目录和别名。也可以右键点击应用搜索结果设置别名。移除自定义入口会保留程序文件。

搜索结果跨类别排序。输入完整别名时，对应应用排在普通名称匹配之前。命中方式相同时，优先显示你用这次输入打开得更多的项目。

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
