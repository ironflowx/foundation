// Not compiled: a block doc whose line-leading `*/` closes a comment after `::`.
/**
```
let by = ironflowx_core::SubmitAs:: /* comment
*/ engine();
```
*/
pub fn block_doc() {}
