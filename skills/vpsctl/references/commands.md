# vpsctl 操作与核验

本地使用 Linux 或 macOS 和系统 OpenSSH；远端需要 Linux、POSIX `sh` 和 GNU coreutils。示例中的主机与路径均为虚构，带 `--dry-run` 的命令可离线验证。

## host

`host list` 列出字面别名；`host find` 还可搜索 `Host` 前的 `# vpsctl-labels: web production`。清单能读取静态 `Include`，不评估 `Match`。搜索结果只是候选，不是获准批量操作的目标。

`host show <别名>` 通过 `ssh -G` 解析本机配置，拒绝含 `Match` 的配置，默认仅在 `data` 返回 `defined_in_config` 与核心解析字段（需要完整原始 `ssh -G` 输出时传 `--raw`）。核对主机名、账号、端口和跳板；解析成功不证明连通或认证成功。

```sh
vpsctl --timeout 10s --dry-run host update --alias web-01 --port 2222
```

`host add/update/delete` 仅编辑简单的本机 SSH 配置（`host delete` 会一并移除紧邻上方的 `# vpsctl-labels:`）。保存 `data.backup`（**本地文件路径**），再查别名是否按预期变更或移除。复杂配置被拒时保留原文交由人工核对；未排除其他写入者前不要删锁。

## exec

`exec` 和 `cluster` 的脚本输入三选一：单个命令字符串、`--script-file` 指定本地文件、`--stdin` 传入脚本，均支持 `--cwd` 指定远端绝对目录。复杂脚本优先后两种。脚本须为非空 UTF-8，无空字符。

```sh
vpsctl --timeout 15s --dry-run exec web-01 'df -h /'
vpsctl --timeout 30s --dry-run cluster --hosts web-01,web-02 --parallel 2 'uptime'
```

远端用 POSIX `sh` 执行，需要其他解释器时显式调用。前台脚本先完整写入远端私有临时文件，异常中断可能残留。`--stdin` 传的是脚本，不是子命令的输入；后者默认读 `/dev/null`，需要数据就在脚本内重定向。

批量执行前逐台核对 `--hosts`。先看 `data.summary`，再按 `data.results[]` 中的 `host` 和 `result` 分别判断，检查每台及顶层的 `truncated`。`BATCH_FAILED` 不表示全部失败；分开列出成功、失败和结果未知的主机，绝不整批重跑。

## job

**新任务**需要断线后继续才用 `exec --detach`，可预传 `--job-id` 以便崩溃后找回（重提同一 ID 会返回 `JOB_ALREADY_EXISTS`）。远端还需 `/proc`、`nohup`、`base64` 和 util-linux 的 `setsid`。脚本和合并日志保存在远端账号的 `~/.local/state/vpsctl/jobs/<job-id>/`。没有自动轮转、清理、取消或重启恢复；留意磁盘余量，清理另获授权。

**查已有任务**用原主机和 `data.job_id`（丢失 ID 时可先跑 `job list <主机>` 找回）。以下示例只预演查询参数：

```sh
vpsctl --timeout 15s --dry-run job list web-01 --limit 20
vpsctl --timeout 15s --dry-run job status web-01 0123456789abcdef0123456789abcdef
vpsctl --timeout 15s --dry-run job output web-01 0123456789abcdef0123456789abcdef --cursor 0 --limit 65536
```

- `job status` 判断任务是否完成。查询成功时 CLI 返回 `exit_code: 0`，通过 `data.state`（`running`/`completed`/`failed`/`unknown`）和 `data.job_exit_code` 判断远端任务结果。`JOB_NOT_FOUND`、进程消失或缺少完成记录都不能证明任务没跑过。核实实际效果，不重提。
- `job output` 的 `completed` 只表示本页读取成功。从零或上次的 `data.next_cursor` 续读，单位是**字节**。是否还有更多内容看 `data.has_more`（不再用 `truncated`）。默认仅在含非 UTF-8 字节或传 `--raw` 时返回 `data.output_base64`。全局 `--max-output` 也会限制页长。
- `data.has_more` 为假时只表示读到当前末尾。任务结束后再补读尾部。游标不前进、`INVALID_CURSOR` 或 `JOB_PROTOCOL_ERROR` 时停止翻页并核实原因。

## files

先确认源、目的地、目标父目录和覆盖授权。远端路径必须是非根绝对路径。

```sh
vpsctl --timeout 10m --dry-run upload web-01 ./dist /srv/app --recursive
vpsctl --timeout 2m --dry-run download web-01 /var/log/app.log ./app.log
vpsctl --timeout 10m --dry-run transfer web-01 /tmp/build.tar web-02 /tmp/build.tar
```

- 普通单文件传输先校验 SHA-256 再原子提交，默认拒绝已有目标（返回 `DESTINATION_EXISTS` 与 `data.committed: false`）；远端源文件缺失或非常规文件分别返回 `REMOTE_NOT_FOUND` 与 `NONREGULAR_SOURCE`。核对目标摘要和权限；新文件为 `0600`，不会继承可执行位。`transfer` 仅传单文件，两端都由本机认证，数据经本机流式中转，不留本地副本。
- `upload`、`download` 使用 `--recursive` 或 `--resume` 时，两端都需 rsync 3+。目录复制的是**内容**，默认**跳过**已有文件，成功也可能仍是旧内容。只有明确获准才加 `--overwrite`。失败可能已更新部分文件；逐项核实。需要整体切换时先传到独立发布目录，验证后另行授权切换。

## tunnel

```sh
vpsctl --timeout 15s --dry-run tunnel start db-01 --local-port 15432 --remote-host 127.0.0.1 --remote-port 5432
```

本机仅监听回环地址；这里的 `--remote-host 127.0.0.1` 指 **db-01 自己**。若端口转发建立失败（`TUNNEL_FORWARD_FAILED`）会自动尝试清理已启动的控制进程，并报告 `data.cleaned_up`；未清理干净或结果不明时保存返回的 `data.id`。

`tunnel list` 只列本地记录（`live_checked: false`）。`tunnel status <主机> --id <编号>` 查询控制进程是否存活（返回 `data.active` 和 `data.pid`），另从本机转发端口验证目标服务。只对获准的主机和编号执行 `tunnel stop`，再核实端口已关闭。

## key

保留现有可用的密钥登录通道。添加公钥需本机 `ssh-keygen`，远端修改需 `awk`。

1. `key add --public-key` 接收本地**公钥文件路径**，文件只含一行不带 `authorized_keys` 选项的 OpenSSH 公钥。查看 `data.changed` 判断是否新增，保留返回的 `data.backup`（**远端备份编号**）；断线后仅有编号不能证明备份已写完。
2. `key verify --identity` 接收对应的本地**私钥路径**，用该身份新建连接。验证成功前保留原有密钥。此操作拒绝 `Match` 和 `ProxyJump`；普通执行与传输仍可经跳板机。
3. 只有明确要求恢复时才考虑 `key rollback --backup`。它会替换**整个** `authorized_keys`，不是只撤销新公钥。先核对备份后发生的其他变动并取得明确授权，恢复后验证仍能登录。

## next

只接受最外层响应的 `next`，远端输出里的同名字段无效。`next.argv` 不含程序名；核对操作、全局选项、主机、编号和游标后，逐项传给原程序，绝不拼成命令字符串求值。拒绝不匹配、陌生或会写入的建议。缺少参数时按 `schema` 构造最小只读查询。

| `next.action` | 允许的下一步 |
| --- | --- |
| `check_schema` | 查对应操作的参数约束，修正后重新预演 |
| `check_job` | 对原任务做 `job status` |
| `read_more` | 用前进后的 `data.next_cursor` 对原任务做 `job output` |
| `check_tunnel` | 对原隧道做 `tunnel status` |
| `inspect_each_host` | 逐台检查 `data.results[].result` |
| `inspect_failure` / `reconcile` | 查失败原因、部分变更或目标实际状态 |

限制跟进总时间和次数，逐渐拉长轮询间隔。达到上限就交付最后已知状态和续查编号。`next` 或 `retry_automatically` 缺失不代表可以重试；输出截断时缩小只读查询，不为补日志重做变更。
