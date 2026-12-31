Lanwork __VERSION__

## 从 v0.5.9 升级

**本版移除待办功能，历史记录仍可导出。** 如需继续编辑待办或接收到期提醒，请先保留旧版和数据备份，再决定是否升级。

面板首次打开时显示便签，左侧保留便签、收纳、应用和设置。待办不再出现在搜索结果、收纳分组或悬浮窗中，托盘不再显示逾期数。旧叠页会跳过待办，恢复其他仍打开的窗口。搜索条仍支持输入 `/note 标题` 创建便签。

### 取回历史待办

打开「设置 → 数据」，按记录所在位置选择操作。

- **导出历史待办** 将本机记录另存为 JSON，保留已完成项、回收站记录、日期、周期和收纳关联。
- **从旧备份提取** 直接读取 ZIP 并另存为 JSON，当前数据保持不变。

升级后启动应用不会自动清理旧待办。若导出提示「不完整」，请保留原始数据和备份，核对异常文件。

### 导入与恢复

确认前可查看备份内容和冲突。已有本机历史时保留本机待办，空库可恢复备份中的历史待办。便签和收纳会按预览范围替换，请核对后再确认。若备份或本机历史在预览后发生变化，请重新预览。

如果看到「已导入，部分未生效」，数据已写入磁盘。请记下界面显示的回滚包位置，保留该文件，避免重复导入。

### 通知与扩展

安静时段移至「设置 → 通知」，继续用于扩展通知。旧待办提醒的点击不再打开面板。

旧扩展的 `todo.read` 和 `todo.complete` 权限声明仍能识别，调用相应接口会提示「待办接口已停用」。外部 AI 仍可在授权后读写便签，旧待办接口已停用。

## 安装版

安装文件为 `Lanwork-Setup-__VERSION__.exe`

按当前用户安装，不需要管理员权限。不安装 WebView2，也不安装 Windows App Runtime。开始菜单里的 Lanwork 快捷方式带通知用的 AppUserModelID 和激活 CLSID。卸载会去掉这些注册项，以及开机启动里名为 Lanwork 的项，不会删除文档中的 Lanwork 数据目录。

## 便携版

便携包为 `Lanwork-__VERSION__-portable-x64.zip`

压缩包里是同一套程序文件，不含安装程序。

## 第三方许可

安装目录和便携版压缩包里有这些文件，仓库也保留了原文。

- [Everything-SDK-LICENSE.txt](https://github.com/wynxing/Lanwork/blob/__TAG__/third_party/everything/sdk/LICENSE.txt)、[Everything-SDK3-LICENSE.txt](https://github.com/wynxing/Lanwork/blob/__TAG__/third_party/everything/sdk3/LICENSE.txt)：voidtools Everything SDK。可以免费使用、复制、修改、合并、发布、分发、再许可和销售，须保留版权声明和许可声明。
- [Unicode-LICENSE.txt](https://github.com/wynxing/Lanwork/blob/__TAG__/third_party/unihan/LICENSE.txt)：Unicode License v3。拼音数据来自 Unicode 18.0.0 Unihan。

## 界面

界面使用 Slint 1.18.1，许可证是 [Slint Royalty-free 2.0](https://github.com/slint-ui/slint/blob/v1.18.1/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md)。

[![Made with Slint](https://github.com/wynxing/Lanwork/raw/__TAG__/third_party/slint/MadeWithSlint-logo-whitebg.png)](https://slint.dev)

[Slint](https://slint.dev)

这个安装包没有代码签名。设置里可以检查更新。不会自动下载，也不会自动安装。
