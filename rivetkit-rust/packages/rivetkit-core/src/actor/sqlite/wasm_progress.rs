//! Progress of Rust-owned SQL futures while a synchronous guest stack cannot yield.
//!
//! Only SQL is polled here, never an application future or JavaScript executor.
//! Detached Rust drivers retain in-flight ownership until ACK/failure, including
//! when a caller stops awaiting. Existing FIFO locks and generation checks apply.
use super::TRANSACTION_COORDINATOR_QUEUE_CAPACITY;
use anyhow::Result;
use std::{
	cell::{Cell, RefCell},
	collections::HashMap,
	future::Future,
	pin::Pin,
	rc::{Rc, Weak},
	task::{Context, Poll, Waker},
};
trait SqlTask {
	fn advance(&self) -> bool;
}
thread_local! {
 static TASKS: RefCell<HashMap<usize, Vec<Weak<dyn SqlTask>>>> = RefCell::default();
 static SYNCHRONOUS_OWNER: Cell<Option<usize>> = const { Cell::new(None) };
}
pub(super) struct SynchronousOwner(Option<usize>);
pub(super) fn enter_synchronous(owner: usize) -> SynchronousOwner {
	SynchronousOwner(SYNCHRONOUS_OWNER.with(|active| active.replace(Some(owner))))
}
impl Drop for SynchronousOwner {
	fn drop(&mut self) {
		SYNCHRONOUS_OWNER.with(|active| active.set(self.0));
	}
}
pub(super) fn is_synchronous(owner: usize) -> bool {
	SYNCHRONOUS_OWNER.with(|active| active.get() == Some(owner))
}
struct State<T> {
	future: Option<Pin<Box<dyn Future<Output = Result<T>>>>>,
	result: Option<Result<T>>,
	completed: bool,
	root_alive: bool,
	driver_attached: bool,
	root_waker: Option<Waker>,
	driver_waker: Option<Waker>,
}
struct Shared<T>(RefCell<State<T>>);
impl<T> SqlTask for Shared<T> {
	fn advance(&self) -> bool {
		let (mut future, waker) = {
			let mut state = self.0.borrow_mut();
			let Some(future) = state.future.take() else {
				return false;
			};
			let waker = state
				.driver_waker
				.clone()
				.or_else(|| state.root_waker.clone())
				.unwrap_or_else(|| Waker::noop().clone());
			(future, waker)
		};
		let result = {
			let mut future = std::pin::pin!(tokio::task::unconstrained(future.as_mut()));
			future.as_mut().poll(&mut Context::from_waker(&waker))
		};
		match result {
			Poll::Pending => {
				self.0.borrow_mut().future = Some(future);
				false
			}
			Poll::Ready(result) => {
				let (root, driver) = {
					let mut state = self.0.borrow_mut();
					state.completed = true;
					if state.root_alive {
						state.result = Some(result);
					}
					(state.root_waker.clone(), state.driver_waker.clone())
				};
				// Wake original tasks only. No application continuation is polled here.
				if let Some(root) = root {
					root.wake_by_ref();
				}
				if let Some(driver) = driver {
					driver.wake_by_ref();
				}
				true
			}
		}
	}
}
pub(super) struct SqlFuture<T: 'static> {
	owner: usize,
	shared: Rc<Shared<T>>,
	registration: Weak<dyn SqlTask>,
}
pub(super) struct SqlDriver<T: 'static> {
	owner: usize,
	shared: Rc<Shared<T>>,
	registration: Weak<dyn SqlTask>,
}
pub(super) fn register<T: 'static>(
	owner: usize,
	future: impl Future<Output = Result<T>> + 'static,
) -> Result<SqlFuture<T>> {
	let shared = Rc::new(Shared(RefCell::new(State {
		future: Some(Box::pin(future)),
		result: None,
		completed: false,
		root_alive: true,
		driver_attached: false,
		root_waker: None,
		driver_waker: None,
	})));
	let task: Rc<dyn SqlTask> = shared.clone();
	let registration = Rc::downgrade(&task);
	TASKS.with(|tasks| {
		let mut tasks = tasks.borrow_mut();
		let members = tasks.entry(owner).or_default();
		members.retain(|member| member.strong_count() > 0);
		if members.len() >= TRANSACTION_COORDINATOR_QUEUE_CAPACITY {
			return Err(super::tx::transaction_queue_full_error());
		}
		if members.len() == TRANSACTION_COORDINATOR_QUEUE_CAPACITY * 3 / 4 {
			tracing::warn!(
				limit = TRANSACTION_COORDINATOR_QUEUE_CAPACITY,
				"WASM SQL progress queue near capacity"
			);
		}
		members.push(registration.clone());
		Ok(())
	})?;
	Ok(SqlFuture {
		owner,
		shared,
		registration,
	})
}
impl<T: 'static> SqlFuture<T> {
	pub(super) fn attach_driver(&self) -> SqlDriver<T> {
		let mut state = self.shared.0.borrow_mut();
		assert!(!state.driver_attached, "SQL driver already attached");
		state.driver_attached = true;
		SqlDriver {
			owner: self.owner,
			shared: self.shared.clone(),
			registration: self.registration.clone(),
		}
	}
}
impl<T: 'static> Future for SqlFuture<T> {
	type Output = Result<T>;
	fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
		let drive = {
			let mut state = self.shared.0.borrow_mut();
			if let Some(result) = state.result.take() {
				return Poll::Ready(result);
			}
			state.root_waker = Some(context.waker().clone());
			!state.driver_attached
		};
		if drive {
			self.shared.advance();
		}
		match self.shared.0.borrow_mut().result.take() {
			Some(result) => Poll::Ready(result),
			None => Poll::Pending,
		}
	}
}
impl<T: 'static> Future for SqlDriver<T> {
	type Output = ();
	fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
		{
			let mut state = self.shared.0.borrow_mut();
			if state.completed {
				return Poll::Ready(());
			}
			state.driver_waker = Some(context.waker().clone());
		}
		self.shared.advance();
		if self.shared.0.borrow().completed {
			Poll::Ready(())
		} else {
			Poll::Pending
		}
	}
}
fn unregister(owner: usize, registration: &Weak<dyn SqlTask>) {
	TASKS.with(|tasks| {
		let mut tasks = tasks.borrow_mut();
		if let Some(members) = tasks.get_mut(&owner) {
			members.retain(|member| !member.ptr_eq(registration) && member.strong_count() > 0);
			if members.is_empty() {
				tasks.remove(&owner);
			}
		}
	});
}
impl<T: 'static> Drop for SqlFuture<T> {
	fn drop(&mut self) {
		let (detached, result) = {
			let mut state = self.shared.0.borrow_mut();
			state.root_alive = false;
			(state.driver_attached, state.result.take())
		};
		drop(result);
		if !detached {
			unregister(self.owner, &self.registration);
		}
	}
}
impl<T: 'static> Drop for SqlDriver<T> {
	fn drop(&mut self) {
		unregister(self.owner, &self.registration);
		let (future, root) = {
			let mut state = self.shared.0.borrow_mut();
			if state.completed {
				return;
			}
			state.completed = true;
			if state.root_alive {
				state.result = Some(Err(anyhow::anyhow!(
					"WASM SQL driver stopped before completion"
				)));
			}
			(state.future.take(), state.root_waker.clone())
		};
		drop(future);
		if let Some(root) = root {
			root.wake_by_ref();
		}
	}
}
/// Only settle ready Rust SQL under the existing FIFO lock; never steal ownership.
pub(super) fn advance_ready(owner: usize) {
	for _ in 0..TRANSACTION_COORDINATOR_QUEUE_CAPACITY {
		let members = TASKS.with(|tasks| tasks.borrow().get(&owner).cloned().unwrap_or_default());
		let completed = members
			.iter()
			.filter_map(Weak::upgrade)
			.map(|task| task.advance())
			.filter(|done| *done)
			.count();
		if completed == 0 {
			break;
		}
	}
}
