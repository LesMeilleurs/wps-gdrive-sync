#import <Foundation/Foundation.h>
#import <Network/Network.h>

int main(int argc, const char * argv[]) {
    @autoreleasepool {
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        nw_path_monitor_t monitor = nw_path_monitor_create();
        dispatch_queue_t queue = dispatch_queue_create("com.lesmeilleurs.wpsdrivesync.netcheck", DISPATCH_QUEUE_SERIAL);
        __block BOOL constrained = NO;
        __block BOOL expensive = NO;
        __block BOOL online = YES;

        nw_path_monitor_set_update_handler(monitor, ^(nw_path_t path) {
            nw_path_status_t st = nw_path_get_status(path);
            online = (st == nw_path_status_satisfied);
            constrained = nw_path_is_constrained(path);
            expensive = nw_path_is_expensive(path);
            nw_path_monitor_cancel(monitor);
            dispatch_semaphore_signal(sem);
        });
        nw_path_monitor_set_queue(monitor, queue);
        nw_path_monitor_start(monitor);

        dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(2 * NSEC_PER_SEC)));
        printf("{\"online\":%s,\"lowDataMode\":%s,\"expensive\":%s}\n",
               online ? "true" : "false",
               constrained ? "true" : "false",
               expensive ? "true" : "false");
    }
    return 0;
}
