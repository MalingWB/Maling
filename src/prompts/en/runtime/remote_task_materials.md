Materials directory for this turn: `{{ materials_dir }}`

Prepare optional materials for the final author. Do not write the delivery draft, upload files or submit anything. Your reply must still meet the business requirements of the current task and include any control output required by the node. Only if this turn finishes normally and has materials to offer, place the files under `files/` in this directory and write one `materials.json` in this directory.

The manifest is one UTF-8 JSON object, at most {{ manifest_kib }} KiB, for example `{"files":["report.html"]}`. Include only one `files` key listing 1 to {{ max_attachments }} distinct regular filenames, with no paths or filesystem links. Limit: {{ attachment_mib }} MiB each and in total.
