use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadOperation {
    #[serde(rename = "system.info")]
    Info,
    #[serde(rename = "files.stat")]
    Stat,
    #[serde(rename = "files.search")]
    Search,
    #[serde(rename = "files.chunk")]
    Chunk,
    #[serde(rename = "files.list")]
    List,
    #[serde(rename = "files.read")]
    Read,
    #[serde(rename = "files.download")]
    Download,
    #[serde(rename = "processes.list")]
    Processes,
}
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub enum WriteOperation {
    #[serde(rename = "files.write")]
    Save,
    #[serde(rename = "files.create")]
    Create,
    #[serde(rename = "files.chmod")]
    Chmod,
    #[serde(rename = "files.append")]
    Append,
    #[serde(rename = "files.install")]
    Install,
    #[serde(rename = "files.mkdir")]
    Mkdir,
    #[serde(rename = "files.rename")]
    Rename,
    #[serde(rename = "files.remove")]
    Remove,
    #[serde(rename = "processes.terminate")]
    Terminate,
    #[serde(rename = "programs.run")]
    Run,
}
pub enum ReadOutput {
    Json(Value),
    Bytes(Vec<u8>),
}
impl ReadOutput {
    pub fn json(self) -> Result<Value> {
        match self {
            Self::Json(v) => Ok(v),
            _ => Err("此操作回傳檔案 bytes".into()),
        }
    }
    pub fn bytes(self) -> Result<Vec<u8>> {
        match self {
            Self::Bytes(v) => Ok(v),
            _ => Err("此操作未回傳檔案 bytes".into()),
        }
    }
}
pub trait ReadTarget: Send + Sync {
    fn read(&self, operation: ReadOperation, input: Value) -> Result<ReadOutput>;
}
pub trait WriteTarget: Send + Sync {
    fn write(&self, operation: WriteOperation, input: Value) -> Result<Value>;
    fn mkdir_private(&self, _path: &str) -> Result<()> {
        Err("UNSUPPORTED_OPERATION: 此 target 不支援私有傳輸目錄".into())
    }
}
pub type ReadHandler = Arc<dyn Fn(&dyn ReadTarget, Value) -> Result<ReadOutput> + Send + Sync>;
pub type WriteHandler = Arc<dyn Fn(&dyn WriteTarget, Value) -> Result<Value> + Send + Sync>;
/// Observes successful reads of one source (for example to remember content
/// the caller already has, so later hooks need not read it again).
pub type ReadObserver = Arc<dyn Fn(ReadOperation, &Value, &ReadOutput) + Send + Sync>;
/// Wraps every write of one source. It receives the operation, its input and
/// `proceed`, which runs the bound handler exactly once. Used for PC-side file
/// history; it must call `proceed` unless it rejects the request.
pub type WriteInterceptor = Arc<
    dyn Fn(WriteOperation, Value, &dyn Fn(Value) -> Result<Value>) -> Result<Value> + Send + Sync,
>;
#[derive(Clone)]
pub struct ReadBinding {
    pub target: String,
    pub execute: ReadHandler,
}
#[derive(Clone)]
pub struct WriteBinding {
    pub target: String,
    pub execute: WriteHandler,
}
impl ReadBinding {
    pub fn new(target: &str, op: ReadOperation) -> Self {
        Self {
            target: target.into(),
            execute: Arc::new(move |t, input| t.read(op, input)),
        }
    }
}
impl WriteBinding {
    pub fn new(target: &str, op: WriteOperation) -> Self {
        Self {
            target: target.into(),
            execute: Arc::new(move |t, input| t.write(op, input)),
        }
    }
}
#[derive(Default)]
pub struct Implementation {
    pub read: HashMap<ReadOperation, ReadBinding>,
    pub write: HashMap<WriteOperation, WriteBinding>,
}
impl Implementation {
    pub fn posix(read_target: &str, write_target: &str) -> Self {
        use ReadOperation as R;
        use WriteOperation as W;
        Self {
            read: [
                R::Info,
                R::Stat,
                R::Search,
                R::Chunk,
                R::List,
                R::Read,
                R::Download,
                R::Processes,
            ]
            .into_iter()
            .map(|op| (op, ReadBinding::new(read_target, op)))
            .collect(),
            write: [
                W::Save,
                W::Create,
                W::Chmod,
                W::Append,
                W::Install,
                W::Mkdir,
                W::Rename,
                W::Remove,
                W::Terminate,
                W::Run,
            ]
            .into_iter()
            .map(|op| (op, WriteBinding::new(write_target, op)))
            .collect(),
        }
    }
}
pub struct ReadSource {
    bindings: HashMap<ReadOperation, ReadBinding>,
    targets: HashMap<String, Arc<dyn ReadTarget>>,
    observer: RwLock<Option<ReadObserver>>,
}
pub struct WriteSource {
    bindings: HashMap<WriteOperation, WriteBinding>,
    targets: HashMap<String, Arc<dyn WriteTarget>>,
    interceptor: RwLock<Option<WriteInterceptor>>,
}
impl ReadSource {
    pub fn new(
        bindings: HashMap<ReadOperation, ReadBinding>,
        targets: HashMap<String, Arc<dyn ReadTarget>>,
    ) -> Result<Self> {
        for b in bindings.values() {
            if !targets.contains_key(&b.target) {
                return Err(format!("找不到 read target: {}", b.target));
            }
        }
        Ok(Self {
            bindings,
            targets,
            observer: RwLock::new(None),
        })
    }
    pub fn invoke(&self, op: ReadOperation, input: Value) -> Result<ReadOutput> {
        let b = self
            .bindings
            .get(&op)
            .ok_or("UNSUPPORTED_OPERATION: 此 ReadSource 未實作此操作")?;
        let observer = self.observer.read().ok().and_then(|o| o.clone());
        match observer {
            None => (b.execute)(self.targets[b.target.as_str()].as_ref(), input),
            Some(observer) => {
                let output = (b.execute)(self.targets[b.target.as_str()].as_ref(), input.clone())?;
                observer(op, &input, &output);
                Ok(output)
            }
        }
    }
    /// Replace (or clear) the observer of successful reads.
    pub fn set_observer(&self, observer: Option<ReadObserver>) {
        if let Ok(mut slot) = self.observer.write() {
            *slot = observer;
        }
    }
    /// The same bindings and targets without an observer. Hooks use this to
    /// read the device without observing themselves or forming a cycle.
    pub fn detached(&self) -> Self {
        Self {
            bindings: self.bindings.clone(),
            targets: self.targets.clone(),
            observer: RwLock::new(None),
        }
    }
    pub fn describe(&self) -> Value {
        serde_json::json!(
            self.bindings
                .iter()
                .map(
                    |(op, b)| serde_json::json!({"source":"read","operation":op,"target":b.target})
                )
                .collect::<Vec<_>>()
        )
    }
}
impl WriteSource {
    pub(crate) fn mkdir_private(&self, path: &str) -> Result<()> {
        let binding = self
            .bindings
            .get(&WriteOperation::Mkdir)
            .ok_or("UNSUPPORTED_OPERATION: 此 WriteSource 未實作 mkdir")?;
        self.targets[binding.target.as_str()].mkdir_private(path)
    }
    pub fn new(
        bindings: HashMap<WriteOperation, WriteBinding>,
        targets: HashMap<String, Arc<dyn WriteTarget>>,
    ) -> Result<Self> {
        for b in bindings.values() {
            if !targets.contains_key(&b.target) {
                return Err(format!("找不到 write target: {}", b.target));
            }
        }
        Ok(Self {
            bindings,
            targets,
            interceptor: RwLock::new(None),
        })
    }
    pub fn invoke(&self, op: WriteOperation, input: Value) -> Result<Value> {
        let b = self
            .bindings
            .get(&op)
            .ok_or("UNSUPPORTED_OPERATION: 此 WriteSource 未實作此操作")?;
        let target = self.targets[b.target.as_str()].as_ref();
        let interceptor = self.interceptor.read().ok().and_then(|i| i.clone());
        match interceptor {
            None => (b.execute)(target, input),
            Some(interceptor) => interceptor(op, input, &|input| (b.execute)(target, input)),
        }
    }
    /// Whether an interceptor (for example file history) wraps this source.
    pub fn intercepted(&self) -> bool {
        self.interceptor.read().is_ok_and(|i| i.is_some())
    }
    /// Replace (or clear) the interceptor wrapping every write of this source.
    pub fn set_interceptor(&self, interceptor: Option<WriteInterceptor>) {
        if let Ok(mut slot) = self.interceptor.write() {
            *slot = interceptor;
        }
    }
    pub fn describe(&self) -> Value {
        serde_json::json!(
            self.bindings
                .iter()
                .map(
                    |(op, b)| serde_json::json!({"source":"write","operation":op,"target":b.target})
                )
                .collect::<Vec<_>>()
        )
    }
}
