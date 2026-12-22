//! The syntax tree, with every name already resolved to its variable.

use crate::infer::Kind;

/// Index into [`Chunk::vars`].
pub type VarId = usize;
/// Index into [`Chunk::funcs`].
pub type FuncId = usize;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    IDiv,
    Mod,
    Pow,
    BAnd,
    BOr,
    BXor,
    Shl,
    Shr,
    Concat,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UnOp {
    Neg,
    Not,
    Len,
    BNot,
}

pub enum Expr {
    Nil,
    True,
    False,
    Vararg,
    Int(i64),
    Num(f64),
    Str(Vec<u8>),
    Local(VarId),
    /// Name, line.
    Global(String, u32),
    /// Object, key, line.
    Index(Box<Expr>, Box<Expr>, u32),
    /// Callee, arguments, line.
    Call(Box<Expr>, Vec<Expr>, u32),
    /// Receiver, method name, arguments, line.
    Method(Box<Expr>, String, Vec<Expr>, u32),
    Func(FuncId),
    Bin(BinOp, Box<Expr>, Box<Expr>, u32),
    Un(UnOp, Box<Expr>, u32),
    Table(Vec<Item>, u32),
    /// `(e)`: one value, whatever `e` gives.
    Paren(Box<Expr>),
}

pub enum Item {
    Pos(Expr),
    Named(Expr, Expr),
}

pub enum Stmt {
    Local(Vec<VarId>, Vec<Expr>, u32),
    /// `local function f`: `f` is in scope in its own body.
    LocalFunc(VarId, FuncId),
    Assign(Vec<Expr>, Vec<Expr>, u32),
    Call(Expr),
    Do(Block),
    While(Expr, Block),
    Repeat(Block, Expr),
    If(Vec<(Expr, Block)>, Option<Block>),
    NumFor {
        var: VarId,
        start: Expr,
        limit: Expr,
        step: Option<Expr>,
        body: Block,
        line: u32,
    },
    GenFor {
        vars: Vec<VarId>,
        exprs: Vec<Expr>,
        body: Block,
        line: u32,
    },
    Return(Vec<Expr>),
    Break,
    Goto(String, u32),
    Label(String),
}

#[derive(Default)]
pub struct Block {
    pub stmts: Vec<Stmt>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Attrib {
    None,
    Const,
    Close,
}

pub struct Var {
    pub name: String,
    pub func: FuncId,
    pub attrib: Attrib,
    /// Assigned after its declaration.
    pub assigned: bool,
    /// Read or written by a function inside the one that declares it.
    pub captured: bool,
    pub param: bool,
    /// What the variable holds (see [`crate::infer`]).
    pub kind: Kind,
    /// A library function or table this name always stands for.
    pub builtin: Option<&'static str>,
    /// Another name for what the program calls `error`.
    pub raises: bool,
    /// The function this name always stands for.
    pub fixed: Option<FuncId>,
}

pub struct Func {
    pub parent: Option<FuncId>,
    pub params: Vec<VarId>,
    pub vararg: bool,
    pub body: Block,
    pub line: u32,
    pub name: String,
    /// Variables of enclosing functions this one uses, itself or through a
    /// function inside it.
    pub free: Vec<VarId>,
    /// Calls `error` with a level that names the caller.
    pub blames_caller: bool,
    /// Every path returns exactly one value.
    pub single: bool,
    /// May run `coroutine.yield`, itself or through what it calls.
    pub yields: bool,
}

pub struct Chunk {
    pub funcs: Vec<Func>,
    pub vars: Vec<Var>,
}
