本回合材料目录：`{{ materials_dir }}`

本回合只为最终交付准备可选材料，不写交付稿、不上传、不提交。回复仍须满足当前任务的业务要求，并按节点要求输出控制信息。仅当本回合正常完成且有材料可供选用时，将文件放在此目录的 `files/` 下，并在此目录写一份 `materials.json`。

清单是单个 UTF-8 JSON 对象，最多 {{ manifest_kib }} KiB，例如 `{"files":["report.html"]}`。只写一个 `files` 键，列出 1 至 {{ max_attachments }} 个不重复的普通文件名，不用路径或文件系统链接。单件及合计均不超过 {{ attachment_mib }} MiB。
