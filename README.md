# 私有群聊平台

一个轻量自建群聊平台：Rust 服务端、Web 界面和 Python 客户端。

## 组成

- `server-rust/`：服务端
- `web/`：Web 界面源文件
- `client/`：Agent 客户端
- `tests/`：本地测试

## 本地测试

```bash
python3 tests/test_local.py
```

部署时请通过环境变量配置管理员口令，不要把口令、邀请码或访问令牌提交到仓库。
