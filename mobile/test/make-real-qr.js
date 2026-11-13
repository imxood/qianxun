// 生成真实网关配对链接的全屏二维码页（手机扫码用）。
// 真实地址与凭据不入库（本仓库开源）：从环境变量 QX_GATE_URL 读取，
// 真实值见 .local/servers.md（gitignore）。
const QR = require('E:/develop/dsh-workspace/qianxun/node_modules/qrcode');
const fs = require('node:fs');

const url = (process.env.QX_GATE_URL || '').trim();
if (!/^http:\/\/[\w.-]+:\d+\/qx-gate\?token=[0-9a-f]{64}$/.test(url)) {
  console.error('用法: QX_GATE_URL="http://<局域网IP>:23090/qx-gate?token=<64hex>" node make-real-qr.js');
  console.error('真实地址与 token 见 .local/servers.md（gitignore，不入库）。');
  process.exit(1);
}

QR.toDataURL(url, { width: 900, margin: 2 }).then(dataUrl => {
  const html =
    '<!doctype html><html><head><meta charset="utf-8"><title>千寻配对</title>' +
    '<body style="margin:0;background:#fff;display:grid;place-items:center;height:100vh">' +
    '<img src="' +
    dataUrl +
    '" style="width:min(92vmin,860px)">' +
    '</body></html>';
  fs.writeFileSync(__dirname + '/pair-qr-real.html', html);
  console.log('ok ->', __dirname + '/pair-qr-real.html');
});
