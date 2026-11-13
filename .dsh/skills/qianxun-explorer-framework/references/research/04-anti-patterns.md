# 04 · 反模式 —— 一次踩过/差点踩的坑(只录有证据的)

> 语料来源:本会话实测。反模式必须配「证据/正确做法」,否则不录。

## 执行环境类
- AM-1 **here-string 管道送 python stdin 会失败**:本执行器实测 2 次落入 REPL 空转(WinError 123 readline)。正确做法:一律落 `.tmp/probe/*.py` 再 `python -X utf8 <脚本>` 执行;空转作业必须当场 job_kill(两次分别 kill pwsh-d97938207d7140f2、pwsh-e128085145094ab5)。
- AM-2 **进程终止以路径为准,不以「看起来像我的」为准**:曾误杀 release 安装版 qianxun.exe(路径 C:\Users\maxu\AppData\Local\qianxun\)破坏用户生产数据。红线:路径不在当前 cwd 链下绝不动。

## 数据安全类
- AM-3 **测试校验读的是构建产物而非源**:verify_apk_netconfig.py 读磁盘上旧 APK(二进制仍含真实 IP 白名单),源 XML 已占位化但校验仍显示 ✓——「校验通过」≠「源已干净」。正确做法:先确认被检对象就是当前源,或注明产物时效。
- AM-4 **占位化后端到端校验会反直觉地失败/假通过**:APK 打包前需临时把 XML 占位换回真实 IP(不入库),流程必须写进文档,否则「占位化后校验永远 ✗」或「旧产物假 ✓」都会误导。

## 探索方法类
- AM-5 **Lead 预设也要被核查**:预设「复用 config.* 帧」被成员核实否决(protocol.rs:151-156 实为 welcome.features 常量 SYNC,Frame 枚举无此帧)→ 新机制改走 mail.* 四帧。「看起来像」不是复用理由。
- AM-6 **文档声明 ≠ 代码事实**:docs 写「砍 LAN 无兼容期」,但手机 M3 客户端未上线就砍=现有手机全断;引「权威文档」前先核对其前提在本时点是否成立。
- AM-7 **第二写入方盲区**:agent note_write 绕过 IPC 层(bridge/assets/index.js:334-339)直接写文件——只修主路径(notes_save)挡不住并发丢数据,安全网必须设在最终汇聚层(同步层 CAS)。
- AM-8 **同形重试失败的操作**:同一失败形态(如 here-string stdin)重发第二次仍是失败;先分析根因换路径,再重试。
