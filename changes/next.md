### Bug fixes
- [agent] Wait for the member task to reach `Waiting` before sending the wake message in `a_message_to_a_member_that_sleeps_starts_its_task_again_with_the_wake`, removing the race with its first run reading messages (#660).
